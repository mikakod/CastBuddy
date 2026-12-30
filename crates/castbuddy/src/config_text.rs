//! The text of castbuddy.toml. What changes in the dashboard goes into it
//! without touching anything else that was written by hand, and settings that
//! are spelled wrong get noticed.

use std::ops::Range;

use toml::{Table, Value};
use toml_edit::{ImDocument, Item};

use crate::config::{expand_bare_bools, Config};

/// `text` with the destinations, stream keys and share links of `config` - all
/// the dashboard ever changes. Only what is different gets touched.
pub fn merge(text: &str, config: &Config) -> anyhow::Result<String> {
    let mut merged = format!("{}\n", expand_bare_bools(text).trim_end());
    let file = ImDocument::parse(merged.as_str())?;
    let was = Table::try_from(Config::parse(&merged)?)?;
    let now = Table::try_from(config)?;
    let mut edits = Vec::new();
    for list in ["destinations", "publish_keys", "shares"] {
        let entries = |config: &'_ Table| -> Vec<Table> {
            let list = config.get(list).and_then(Value::as_array);
            let tables = list.into_iter().flatten().filter_map(Value::as_table);
            tables.cloned().collect()
        };
        edit_list(&file, list, &entries(&was), entries(&now), &mut edits);
    }
    // From the end, so that the other positions stay right. Where one entry is
    // added and the next one removed, removing comes first.
    edits.sort_by_key(|(at, _)| (at.start, at.end));
    for (at, new) in edits.into_iter().rev() {
        merged.replace_range(at, &new);
    }
    merged.truncate(merged.trim_end().len());
    merged.push('\n');
    if text.contains("\r\n") {
        // Written on Windows: keep its line endings as well.
        merged = merged.replace('\n', "\r\n");
    }
    // Should the two ever disagree, the config wins over the comments.
    match Config::parse(&merged).and_then(|c| c.to_text()) {
        Ok(again) if again == config.to_text()? => Ok(merged),
        _ => config.to_text(),
    }
}

/// What has to change in the file for `list` to become `now`. `was` holds the
/// entries as they were read, in the order of the file.
fn edit_list(
    file: &ImDocument<&str>,
    list: &str,
    was: &[Table],
    now: Vec<Table>,
    edits: &mut Vec<(Range<usize>, String)>,
) {
    if was == now {
        return;
    }
    let text = file.raw();
    // Some Windows editors put an invisible mark in front of the first line.
    let first = text.len() - text.trim_start_matches('\u{feff}').len();
    let line_start = |at: usize| text[..at].rfind('\n').map_or(first, |i| i + 1);
    let line_end = |at: usize| text[at..].find('\n').map_or(text.len(), |i| at + i + 1);
    // New entries go behind the ones that are there, or to the end of the file.
    let mut end = text.len();
    let mut now = now.into_iter().peekable();
    match file.get_key_value(list) {
        Some((_, Item::ArrayOfTables(entries))) => {
            for (entry, was) in entries.iter().zip(was) {
                let Some(at) = entry.span() else { continue };
                let lines = line_start(at.start)..line_end(at.end);
                // The order never changes, so it is the next one or it is gone.
                let Some(same) = now.next_if(|e| e.get("id") == was.get("id")) else {
                    let gap = text[lines.end..].starts_with('\n') as usize;
                    edits.push((lines.start..lines.end + gap, String::new()));
                    continue;
                };
                end = lines.end;
                for (key, value) in &same {
                    match entry.get(key) {
                        Some(old) if is_same(old, value) => {}
                        Some(old) => {
                            edits.extend(old.span().map(|at| (at, value.to_string())));
                        }
                        // Left out on purpose: the default is still right.
                        None if key != "id" && was.get(key) == Some(value) => {}
                        None => edits.push((end..end, format!("{key} = {value}\n"))),
                    }
                }
            }
        }
        // `destinations = []`, or all of them in one line.
        Some((key, all)) => {
            if let (Some(key), Some(all)) = (key.span(), all.span()) {
                let line = line_end(all.end);
                let comment = text[all.end..line].find('#').map(|i| all.end + i);
                edits.push((key.start..comment.unwrap_or(line), String::new()));
            }
        }
        None => {}
    }
    for entry in now {
        edits.push((end..end, format!("\n[[{list}]]\n{entry}")));
    }
}

fn is_same(old: &Item, new: &Value) -> bool {
    match new {
        Value::String(s) => old.as_str() == Some(s),
        Value::Integer(i) => old.as_integer() == Some(*i),
        Value::Boolean(b) => old.as_bool() == Some(*b),
        _ => false,
    }
}

/// Settings the daemon does not know, almost always a typo. Worth a warning:
/// `stict = true` would otherwise silently leave strict mode off.
pub fn unknown_settings(text: &str) -> Vec<String> {
    let known = Config {
        // One of each, to know what belongs there.
        destinations: vec![Default::default()],
        publish_keys: vec![Default::default()],
        shares: vec![Default::default()],
        ..Default::default()
    };
    let (Ok(file), Ok(known)) = (
        expand_bare_bools(text).parse::<Table>(),
        Table::try_from(known),
    ) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (section, value) in &file {
        match (value, known.get(section)) {
            (Value::Table(have), Some(Value::Table(want))) => {
                check_names(&format!("[{section}]"), have, want, &mut out);
            }
            (Value::Array(entries), Some(Value::Array(want))) => {
                let want = want.first().and_then(Value::as_table);
                for (have, want) in entries
                    .iter()
                    .filter_map(Value::as_table)
                    .zip(want.iter().cycle())
                {
                    check_names(&format!("[[{section}]]"), have, want, &mut out);
                }
            }
            (_, Some(_)) => {}
            (_, None) => out.push(format!("unknown section or setting `{section}` is ignored")),
        }
    }
    out.dedup();
    out
}

fn check_names(place: &str, have: &Table, want: &Table, out: &mut Vec<String>) {
    let underscores = |name: &str| name.replace('-', "_");
    for name in have.keys() {
        // `public-url` may also be written as `public_url`. The other way
        // round, `media_dir` has only one spelling.
        if want.keys().any(|k| k == name || underscores(k) == *name) {
            continue;
        }
        let meant = want.keys().find(|k| underscores(k) == underscores(name));
        let hint = meant.map_or(String::new(), |k| format!(", it is spelled `{k}`"));
        out.push(format!("{place} unknown setting `{name}` is ignored{hint}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Destination, Share};

    fn link(id: &str) -> Share {
        Share {
            id: id.into(),
            name: "a \"b\" # c".into(),
            kind: "live".into(),
            target: "ingest".into(),
            expires: 0,
            created: 1,
        }
    }

    fn destination(id: &str) -> Destination {
        Destination {
            id: id.into(),
            name: "YT".into(),
            url: "rtmp://a/b".into(),
            key: "k".into(),
            enabled: true,
            accept_any_certificate: false,
        }
    }

    /// Change the config in `text` like the dashboard does.
    fn save(text: &str, change: impl FnOnce(&mut Config)) -> String {
        let mut config = Config::parse(text).unwrap();
        change(&mut config);
        let saved = merge(text, &config).unwrap();
        let again = Config::parse(&saved).unwrap();
        assert_eq!(again.to_text().unwrap(), config.to_text().unwrap());
        assert_eq!(merge(&saved, &config).unwrap(), saved, "saving again");
        saved
    }

    const MINE: &str = "\
# my file
destinations = [] # none yet

[server]
port = 81 # not 80
public_url = \"a.example\"
public-url-enabled = yes
# media_dir = \"later\"

# for Anna
[[publish_keys]]
id = \"anna\" # her name
name = \"Anna\"
path = \"anna\"
# never show this
key = 'K'
created = 1

[[publish_keys]]
id = \"ben\"
name = \"Ben\"
path = \"ben\"
key = \"L\"
created = 2
enabled = true

[mediamtx]
strict = true
# rtmps_bind = \"0.0.0.0\"
";

    #[test]
    fn saving_only_touches_what_was_changed() {
        let mine = MINE.replace("= yes", "= \"yes\"");
        assert_eq!(save(MINE, |_| {}), mine, "nothing changed");

        let paused = save(MINE, |c| c.publish_keys[1].enabled = false);
        assert_eq!(paused, mine.replace("enabled = true", "enabled = false"));

        // A setting that was left out is added, the rest stays.
        let paused = save(MINE, |c| c.publish_keys[0].enabled = false);
        assert_eq!(
            paused,
            mine.replace("created = 1\n", "created = 1\nenabled = false\n")
        );

        // Commented settings belong to the section above, not to the entry.
        let gone = save(MINE, |c| drop(c.publish_keys.remove(0)));
        let (start, end) = (
            mine.find("[[publish_keys]]").unwrap(),
            mine.rfind("[[publish_keys]]").unwrap(),
        );
        assert_eq!(gone, format!("{}{}", &mine[..start], &mine[end..]));
    }

    #[test]
    fn new_entries_join_the_others() {
        let mine = MINE.replace("= yes", "= \"yes\"");
        let saved = save(MINE, |c| {
            c.destinations.push(destination("yt"));
            c.shares.push(link("ONE"));
        });
        let kept = mine.replace("destinations = [] # none yet", "# none yet");
        assert!(saved.starts_with(kept.trim_end()), "{saved}");
        let saved = save(&saved, |c| {
            c.shares.push(link("TWO"));
            c.destinations.push(destination("twitch"));
        });
        assert!(saved.starts_with(kept.trim_end()), "{saved}");
        let order: Vec<_> = ["\"yt\"", "\"twitch\"", "\"ONE\"", "\"TWO\""]
            .map(|id| saved.find(id).unwrap())
            .into();
        assert!(order.is_sorted(), "{saved}");
        assert!(!saved.contains("\n\n\n"), "{saved}");
        // All gone again: as if nothing had happened.
        let empty = save(&saved, |c| {
            c.destinations.clear();
            c.shares.clear();
        });
        assert_eq!(empty, kept);
    }

    #[test]
    fn an_entry_can_take_the_place_of_another() {
        let text = "\u{feff}[[shares]]\nid = \"A\"\nname = \"a\"\nkind = \"live\"\ntarget = \"x\"\ncreated = 1\n\
                    [[destinations]]\nid = \"b\"\nname = \"b\"\nurl = \"rtmp://a/b\"\n# the end\n";
        let saved = save(text, |c| {
            c.shares.push(link("NEW"));
            c.destinations.clear();
        });
        assert!(saved.starts_with(&text[..60]), "{saved}");
        assert!(saved.ends_with("created = 1\n# the end\n"), "{saved}");
        let saved = save(text, |c| c.shares.clear());
        assert!(saved.starts_with("\u{feff}[[destinations]]"), "{saved}");
    }

    #[test]
    fn windows_line_endings_stay() {
        let saved = save(&MINE.replace('\n', "\r\n"), |c| {
            c.shares.push(link("ONE"));
            c.publish_keys[1].enabled = false;
        });
        assert_eq!(saved.matches('\n').count(), saved.matches("\r\n").count());
    }

    #[test]
    fn entries_in_one_line_and_without_ids_can_be_changed() {
        let text = "destinations = [{ name = \"a\", url = \"rtmp://a/b\" }]\n[server]\n";
        let saved = save(text, |c| c.destinations[0].enabled = true);
        assert!(saved.starts_with("[server]\n"), "{saved}");

        let entry = "[[destinations]]\nid = \"yt\"\nname = \"YT\"\nurl = \"rtmp://a/b\" # mine\n";
        let text = format!("{entry}\n{entry}\n{}", entry.replace("id = \"yt\"\n", ""));
        let saved = save(&text, |c| c.destinations[2].enabled = true);
        assert_eq!(saved.matches("# mine").count(), 3, "{saved}");
        for id in ["yt", "yt-2", "yt-3"] {
            assert!(saved.contains(&format!("id = \"{id}\"")), "{id}: {saved}");
        }
    }

    #[test]
    fn misspelled_settings_are_noticed() {
        let text = "[server]\npublic-bind = \"0.0.0.0\"\npublic_url_enabled = true\ntrusted_proxies = []\n\
                    [mediamtx]\nstict = true\nrtmp_bind = \"0.0.0.0\"\n[[destinations]]\nenabeld = true\n\
                    [[destinations]]\nenabeld = true\nid = \"\"\n[publish-keys]\n";
        assert_eq!(
            unknown_settings(text),
            [
                "[server] unknown setting `public-bind` is ignored, it is spelled `public_bind`",
                "[mediamtx] unknown setting `stict` is ignored",
                "[[destinations]] unknown setting `enabeld` is ignored",
                "unknown section or setting `publish-keys` is ignored",
            ]
        );
    }
}
