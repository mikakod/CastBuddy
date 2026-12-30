//! What MediaMTX is told: the config file generated in managed mode, and the
//! user database that is also pushed to a running MediaMTX.
//!
//! Security model:
//! - this machine and the trusted networks (see `trusted_networks`) may publish
//!   to `ingest`/`player` and watch without credentials;
//! - everybody else needs a stream key, and it opens exactly one path. Watching
//!   from outside goes through share links, never through MediaMTX itself;
//! - the control API can run commands on this machine, so in managed mode only
//!   the daemon can use it, with a password that changes on every start;
//! - browsers get no cross-origin access, and on this machine the web ports
//!   show a certificate that only the daemon trusts: no website may read the
//!   stream or go live;
//! - every protocol CastBuddy does not use is off;
//! - `strict` removes the wildcard path, so unknown names are refused;
//! - TLS certs enable RTMPS on :1936. When that listener is reachable from
//!   outside, cleartext RTMP is pinned to loopback regardless of `rtmp_bind`:
//!   unencrypted streams and keys never leave the machine.

use std::collections::BTreeSet;

use serde_json::{json, Map, Value};

use crate::config::{
    host_port, is_loopback, join_host_port, parse_network, Config, MediaMtxConfig, MediaMtxMode,
    PublishKey, INGEST_PATH, PLAYER_PATH, RTMPS_PORT,
};

/// User name of the daemon itself in MediaMTX's user database.
pub const API_USER: &str = "castbuddy";

/// Names a new stream key never gets: `any` means "no password" to MediaMTX,
/// `all`/`all_others` are its catch-all paths, and the rest is ours.
const RESERVED: [&str; 6] = [
    "any",
    "all",
    "all_others",
    INGEST_PATH,
    PLAYER_PATH,
    API_USER,
];

const LOOPBACK: [&str; 2] = ["127.0.0.1", "::1"];
const PRIVATE: [&str; 3] = ["192.168.0.0/16", "10.0.0.0/8", "172.16.0.0/12"];

/// Credentials for MediaMTX's control API.
#[derive(Clone)]
pub struct ApiAuth {
    pub user: String,
    pub pass: String,
}

impl ApiAuth {
    pub fn random() -> Self {
        Self {
            user: API_USER.into(),
            pass: crate::keys::secret(32),
        }
    }

    /// `http://user:pass@host` in `api_url` (external mode).
    pub fn from_url(url: &str) -> Option<Self> {
        let url = url.trim().parse::<reqwest::Url>().ok()?;
        let plain = |s: &str| percent_encoding_decode(s).unwrap_or_else(|| s.to_string());
        (!url.username().is_empty()).then(|| Self {
            user: plain(url.username()),
            pass: plain(url.password().unwrap_or("")),
        })
    }
}

/// `%40` -> `@`, for credentials inside a URL. None = not valid text.
fn percent_encoding_decode(s: &str) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%' {
            let hex = [bytes.next()?, bytes.next()?];
            out.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            out.push(b);
        }
    }
    String::from_utf8(out).ok()
}

/// MediaMTX release. It refuses to start on a key it does not know, so what
/// is written depends on the installed version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u32, u32, u32);

impl Version {
    /// From the output of `mediamtx --version`, e.g. "v1.21.2".
    pub fn parse(output: &str) -> Option<Self> {
        output.split_whitespace().find_map(|word| {
            let mut parts = word.strip_prefix('v')?.splitn(3, '.');
            let mut next = || {
                let digits = parts.next()?;
                let end = digits
                    .find(|c: char| !c.is_ascii_digit())
                    .unwrap_or(digits.len());
                digits[..end].parse::<u32>().ok()
            };
            Some(Version(next()?, next()?, next()?))
        })
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "v{}.{}.{}", self.0, self.1, self.2)
    }
}

/// True for names a stream key may use as its MediaMTX user or path without
/// taking over something else.
pub fn is_free_name(name: &str) -> bool {
    !RESERVED.contains(&name)
}

/// Why MediaMTX would choke on this (hand-written) key, or what else it would
/// open up. None = fine.
pub fn key_problem(key: &PublishKey) -> Option<&'static str> {
    if matches!(key.id.as_str(), "" | "any" | API_USER) {
        Some("its id is reserved")
    } else if matches!(key.path.as_str(), "all" | "all_others") || key.path.starts_with('~') {
        Some("its path would match every stream")
    } else if !crate::hls::is_stream_path(&key.path) {
        Some("its path contains characters MediaMTX does not allow")
    } else if key.key.trim().is_empty() {
        Some("it has no secret")
    } else if key.key.starts_with("REPLACE_ME") {
        // Copied from the example file that came with 0.1.1 and older.
        Some("its secret comes from the example file, so everybody knows it. Create a new key instead")
    } else {
        None
    }
}

fn usable_keys(cfg: &Config) -> impl Iterator<Item = &PublishKey> {
    cfg.publish_keys
        .iter()
        .filter(|k| k.enabled && key_problem(k).is_none())
}

/// Networks that may publish to `ingest`/`player` and watch without a key.
fn anonymous_networks(mt: &MediaMtxConfig) -> Vec<String> {
    let mut nets: Vec<String> = LOOPBACK.map(String::from).to_vec();
    if mt.mode == MediaMtxMode::Managed {
        nets.extend(mt.own_addresses().iter().map(|ip| ip.to_string()));
    }
    if !mt.trusted_networks.is_empty() {
        nets.extend(
            mt.trusted_networks
                .iter()
                .filter_map(|s| Some(parse_network(s)?.to_string())),
        );
    } else if mt.mode == MediaMtxMode::External || !mt.rtmps_public() {
        nets.extend(PRIVATE.map(String::from));
    }
    nets
}

/// MediaMTX's user database. `api` = the credentials the daemon itself uses;
/// None only for an external MediaMTX that is reached without any.
pub fn auth_users(cfg: &Config, api: Option<&ApiAuth>) -> Vec<Value> {
    let mt = &cfg.mediamtx;
    let mut users = vec![json!({
        "user": "any",
        "pass": "",
        "ips": anonymous_networks(mt),
        // Stream-key paths are deliberately not listed: they need their key
        // from everywhere, this machine included.
        "permissions": [
            {"action": "publish", "path": INGEST_PATH},
            {"action": "publish", "path": PLAYER_PATH},
            {"action": "read"},
            {"action": "playback"},
        ],
    })];
    users.push(match api {
        Some(auth) => json!({
            "user": auth.user,
            "pass": crate::keys::mediamtx_hash(&auth.pass),
            "ips": [],
            "permissions": [{"action": "api"}],
        }),
        // Keep the door exactly as wide as the daemon needs it.
        None => json!({
            "user": "any",
            "pass": "",
            "ips": if is_loopback(&host_port(&mt.api_url, 9997).0) {
                LOOPBACK.to_vec()
            } else {
                LOOPBACK.iter().chain(&PRIVATE).copied().collect()
            },
            "permissions": [{"action": "api"}],
        }),
    });
    users.extend(usable_keys(cfg).map(|k| {
        json!({
            "user": k.id,
            "pass": crate::keys::mediamtx_hash(&k.key),
            "ips": [],
            // One plain string; an array makes MediaMTX reject the config.
            "permissions": [{"action": "publish", "path": k.path}],
        })
    }));
    users
}

/// True if MediaMTX works with the users in `wanted`. It reports them in its
/// own notation, and without passwords.
pub fn same_users(wanted: &[Value], reported: &Value) -> bool {
    let texts = |list: &Value, text: fn(&Value) -> String| -> BTreeSet<String> {
        list.as_array().into_iter().flatten().map(text).collect()
    };
    let ip = |v: &Value| {
        parse_network(v.as_str().unwrap_or(""))
            .map(|n| n.to_string())
            .unwrap_or_default()
    };
    let permission = |v: &Value| format!("{} {}", v["action"], v["path"].as_str().unwrap_or(""));
    let essence = |u: &Value| {
        (
            u["user"].clone(),
            texts(&u["ips"], ip),
            texts(&u["permissions"], permission),
        )
    };
    reported
        .as_array()
        .is_some_and(|r| wanted.iter().map(essence).eq(r.iter().map(essence)))
}

/// The config file for managed mode. JSON is valid YAML, and generating it
/// leaves no quoting to get wrong. `version` None = unknown, assume current.
pub fn render(cfg: &Config, version: Option<Version>, api: &ApiAuth) -> String {
    let mt = &cfg.mediamtx;
    let since = |min: Version| version.is_none_or(|v| v >= min);
    let address = |url: &str, port: u16| {
        let (host, port) = host_port(url, port);
        join_host_port(&host, port)
    };
    let port = |url: &str, port: u16| host_port(url, port).1;

    let mut c = Map::new();
    let mut set = |key: &str, value: Value| {
        c.insert(key.into(), value);
    };
    set("logLevel", json!("info"));
    set("api", json!(true));
    set("apiAddress", json!(address(&mt.api_url, 9997)));

    // MediaMTX turns RTSP, SRT and MoQ on by default, on every interface.
    for unused in ["rtsp", "srt", "playback", "metrics", "pprof"] {
        set(unused, json!(false));
    }
    if since(Version(1, 19, 0)) {
        set("moq", json!(false));
    }

    set("rtmp", json!(true));
    set(
        "rtmpAddress",
        json!(join_host_port(mt.plain_rtmp_bind(), mt.rtmp_port())),
    );
    if mt.tls_enabled() {
        set("rtmpEncryption", json!("optional"));
        set(
            "rtmpsAddress",
            json!(join_host_port(mt.rtmps_bind(), RTMPS_PORT)),
        );
        set("rtmpServerCert", json!(mt.tls_cert.trim()));
        set("rtmpServerKey", json!(mt.tls_key.trim()));
    }
    // Do not lower hlsSegmentCount below 7: MediaMTX then refuses to serve
    // low-latency HLS. Latency comes from the segment and part durations.
    set("hls", json!(true));
    set(
        "hlsAddress",
        json!(join_host_port(&mt.hls_bind, port(&mt.hls_url, 8888))),
    );
    set("webrtc", json!(true));
    set(
        "webrtcAddress",
        json!(join_host_port(&mt.webrtc_bind, port(&mt.webrtc_url, 8889))),
    );
    set(
        "webrtcLocalUDPAddress",
        json!(join_host_port(&mt.webrtc_bind, 8189)),
    );

    // Closed to other devices, these two only have to talk to CastBuddy. The
    // certificate keeps websites out, see `local_tls`.
    for (server, bind) in [("hls", &mt.hls_bind), ("webrtc", &mt.webrtc_bind)] {
        if crate::local_tls::covers(bind) {
            let [certificate, key] = mt.web_tls_files();
            set(&format!("{server}Encryption"), json!(true));
            set(&format!("{server}ServerCert"), json!(certificate));
            set(&format!("{server}ServerKey"), json!(key));
        }
    }

    // The default "*" would let every website read the stream of whoever has
    // it open. The dashboard and share pages proxy it instead.
    for server in ["api", "hls", "webrtc"] {
        if since(Version(1, 16, 0)) {
            set(&format!("{server}AllowOrigins"), json!([]));
        } else {
            set(&format!("{server}AllowOrigin"), json!(""));
        }
    }

    set("authInternalUsers", json!(auth_users(cfg, Some(api))));
    let paths: BTreeSet<&str> = if mt.strict {
        [INGEST_PATH, PLAYER_PATH]
            .into_iter()
            .chain(usable_keys(cfg).map(|k| k.path.as_str()))
            .collect()
    } else {
        ["all_others"].into()
    };
    set(
        "paths",
        paths
            .iter()
            .map(|p| (p.to_string(), json!({"source": "publisher"})))
            .collect::<Map<_, _>>()
            .into(),
    );

    format!(
        "# Generated by CastBuddy and overwritten on every change - edit castbuddy.toml instead.\n{:#}\n",
        Value::Object(c)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(toml: &str) -> Config {
        Config::parse(toml).unwrap()
    }

    fn rendered(cfg: &Config, version: Option<Version>) -> Value {
        let auth = ApiAuth {
            user: API_USER.into(),
            pass: "secret".into(),
        };
        let text = render(cfg, version, &auth);
        serde_json::from_str(text.split_once('\n').unwrap().1).unwrap()
    }

    const KEY: &str = "[[publish_keys]]\nname = \"n\"\ncreated = 0\nkey = \"K\"\n";

    #[test]
    fn nothing_listens_beyond_loopback_by_default() {
        let y = rendered(&Config::default(), None);
        for (key, value) in y.as_object().unwrap() {
            if key.ends_with("Address") {
                assert!(
                    value.as_str().unwrap().starts_with("127.0.0.1:"),
                    "{key} = {value}"
                );
            }
        }
        for off in ["rtsp", "srt", "moq", "playback", "metrics", "pprof"] {
            assert_eq!(y[off], false, "{off}");
        }
        for origins in ["apiAllowOrigins", "hlsAllowOrigins", "webrtcAllowOrigins"] {
            assert_eq!(y[origins], json!([]), "{origins}");
        }
    }

    #[test]
    fn closed_web_ports_show_a_certificate_no_browser_trusts() {
        let y = rendered(&Config::default(), None);
        for server in ["hls", "webrtc"] {
            assert_eq!(y[format!("{server}Encryption")], true, "{server}");
            for (key, ending) in [("ServerCert", "crt"), ("ServerKey", "key")] {
                let file = format!("mediamtx.generated.yml.{ending}");
                assert_eq!(y[format!("{server}{key}")], *file, "{server}");
            }
        }
        // Whoever opens one to the network has players that do not know it.
        let y = rendered(&cfg("[mediamtx]\nhls_bind = \"0.0.0.0\""), None);
        assert!(y.get("hlsEncryption").is_none());
        assert_eq!(y["webrtcEncryption"], true);
    }

    #[test]
    fn unknown_keys_are_never_sent_to_old_versions() {
        let old = rendered(&Config::default(), Version::parse("v1.15.0"));
        assert!(old.get("moq").is_none() && old.get("hlsAllowOrigins").is_none());
        assert_eq!(old["hlsAllowOrigin"], "");
        let mid = rendered(&Config::default(), Version::parse("v1.18.2"));
        assert!(mid.get("moq").is_none());
        assert_eq!(mid["hlsAllowOrigins"], json!([]));
        assert_eq!(
            rendered(&Config::default(), Version::parse("v1.19.0"))["moq"],
            false
        );
    }

    #[test]
    fn versions_are_parsed_and_ordered() {
        assert_eq!(Version::parse("v1.21.2\n"), Some(Version(1, 21, 2)));
        assert_eq!(
            Version::parse("MediaMTX v1.9.3-dirty"),
            Some(Version(1, 9, 3))
        );
        assert_eq!(Version::parse("unknown"), None);
        assert!(Version(1, 9, 3) < Version(1, 19, 0));
    }

    #[test]
    fn listeners_follow_the_configured_urls_and_binds() {
        let y = rendered(
            &cfg("[mediamtx]\napi_url = \"http://127.0.0.1:9443\"\nrtmp_url = \"rtmp://127.0.0.1:2935\"\n\
                  hls_url = \"http://127.0.0.1:18888\"\nrtmp_bind = \"0.0.0.0\"\nhls_bind = \"::1\""),
            None,
        );
        assert_eq!(y["apiAddress"], "127.0.0.1:9443");
        assert_eq!(y["rtmpAddress"], "0.0.0.0:2935");
        assert_eq!(y["hlsAddress"], "[::1]:18888");
    }

    #[test]
    fn only_the_daemon_may_use_the_control_api() {
        let y = rendered(&cfg(&format!("{KEY}id = \"g\"\npath = \"g\"")), None);
        let users = y["authInternalUsers"].as_array().unwrap();
        let with_api: Vec<_> = users
            .iter()
            .filter(|u| u["permissions"].to_string().contains("\"api\""))
            .collect();
        assert_eq!(with_api.len(), 1);
        assert_eq!(with_api[0]["user"], API_USER);
        assert!(with_api[0]["pass"].as_str().unwrap().starts_with("sha256:"));
    }

    #[test]
    fn strangers_can_neither_watch_nor_publish() {
        let users = auth_users(&Config::default(), None);
        for user in users.iter().filter(|u| u["user"] == "any") {
            // An empty list means "everyone" to MediaMTX.
            assert!(!user["ips"].as_array().unwrap().is_empty(), "{user}");
        }
    }

    #[test]
    fn exposed_rtmps_pins_cleartext_and_stops_trusting_the_lan() {
        let tls = "[mediamtx]\nrtmp_bind = \"0.0.0.0\"\ntls_cert = \"c\"\ntls_key = \"k\"\n";
        let exposed = format!("{tls}rtmps_bind = \"0.0.0.0\"\n");
        let y = rendered(&cfg(&exposed), None);
        assert_eq!(y["rtmpAddress"], "127.0.0.1:1935");
        assert_eq!(y["rtmpsAddress"], "0.0.0.0:1936");
        assert_eq!(
            y["authInternalUsers"][0]["ips"],
            json!(["127.0.0.1", "::1"])
        );
        // Unless the operator says who is trusted.
        let y = rendered(
            &cfg(&format!(
                "{exposed}trusted_networks = [\"192.168.1.7\", \"junk\"]"
            )),
            None,
        );
        assert_eq!(
            y["authInternalUsers"][0]["ips"],
            json!(["127.0.0.1", "::1", "192.168.1.7/32"])
        );
        // Without TLS nothing changes for a LAN setup.
        let y = rendered(&cfg("[mediamtx]\nrtmp_bind = \"0.0.0.0\""), None);
        assert_eq!(
            y["authInternalUsers"][0]["ips"].as_array().unwrap().len(),
            5
        );
    }

    #[test]
    fn awkward_keys_cannot_break_or_widen_the_config() {
        let bad = [
            ("any", "x"),
            ("castbuddy", "x"),
            ("a", "all"),
            ("b", "all_others"),
            ("c", "~^.*$"),
            ("d", "../x"),
        ];
        let mut text = String::from("[mediamtx]\nstrict = true\n");
        for (id, path) in bad
            .iter()
            .chain(&[("ok", "ok"), ("twin", "ok"), ("mine", "ingest")])
        {
            text += &format!("{KEY}id = \"{id}\"\npath = \"{path}\"\n");
        }
        let y = rendered(&cfg(&text), None);
        let paths: Vec<&String> = y["paths"].as_object().unwrap().keys().collect();
        assert_eq!(paths, ["ingest", "ok", "player"]);
        let users: Vec<&str> = y["authInternalUsers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u["user"].as_str().unwrap())
            .collect();
        assert_eq!(users, ["any", "castbuddy", "ok", "twin", "mine"]);
    }

    #[test]
    fn a_forgotten_user_database_is_noticed() {
        let c = cfg(&format!(
            "[mediamtx]\nmode = \"external\"\n{KEY}id = \"g\"\npath = \"g\""
        ));
        let wanted = auth_users(&c, None);
        // As reported by v1.21.2 after these were set ...
        let mut reported = json!([
            {"user": "any", "pass": "", "ips": ["10.0.0.0/8", "127.0.0.1/32", "172.16.0.0/12", "192.168.0.0/16", "::1/128"],
             "permissions": [{"action": "publish", "path": "ingest"}, {"action": "publish", "path": "player"},
                             {"action": "read", "path": ""}, {"action": "playback", "path": ""}]},
            {"user": "any", "pass": "", "ips": ["127.0.0.1/32", "::1/128"], "permissions": [{"action": "api", "path": ""}]},
            {"user": "g", "pass": "<redacted>", "ips": [], "permissions": [{"action": "publish", "path": "g"}]}]);
        assert!(same_users(&wanted, &reported));
        reported[2]["permissions"][0]["path"] = json!("other");
        assert!(!same_users(&wanted, &reported));
        // ... and after a restart with its own config.
        assert!(!same_users(
            &wanted,
            &json!([{"user": "any", "pass": "", "ips": [], "permissions": [{"action": "publish", "path": ""}]}])
        ));
        assert!(!same_users(&wanted, &Value::Null));
    }

    #[test]
    fn external_api_access_is_not_widened() {
        let api_entry = |toml: &str| {
            let c = cfg(toml);
            auth_users(&c, ApiAuth::from_url(&c.mediamtx.api_url).as_ref())[1].clone()
        };
        let local = api_entry("[mediamtx]\nmode = \"external\"");
        assert_eq!(
            (&local["user"], &local["ips"]),
            (&json!("any"), &json!(["127.0.0.1", "::1"]))
        );
        let remote =
            api_entry("[mediamtx]\nmode = \"external\"\napi_url = \"http://mediamtx:9997\"");
        assert_eq!(remote["ips"].as_array().unwrap().len(), 5);
        let with_password = api_entry(
            "[mediamtx]\nmode = \"external\"\napi_url = \"http://admin:p%40ss@mediamtx:9997\"",
        );
        assert_eq!(with_password["user"], "admin");
        assert_eq!(with_password["pass"], crate::keys::mediamtx_hash("p@ss"));
    }
}
