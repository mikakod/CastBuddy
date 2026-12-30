import { FormEvent, useState } from "react";
import { api, Share, StatusReply } from "./api";
import FileBrowser from "./FileBrowser";
import { useAction, usePoll } from "./hooks";
import { CopyRow, DOCS, ErrorText } from "./ui";

const HOUR = 3600;
const LIFETIMES: [string, number][] = [
  ["never expires", 0],
  ["for 1 hour", HOUR],
  ["for 6 hours", 6 * HOUR],
  ["for 1 day", 24 * HOUR],
  ["for 1 week", 7 * 24 * HOUR],
  ["for 30 days", 30 * 24 * HOUR],
];

const KINDS: Record<Share["kind"], string> = { live: "live stream", file: "file", folder: "folder" };

const unixNow = () => Math.floor(Date.now() / 1000);

export default function ShareLinks({ status }: { status: StatusReply }) {
  const { data: shares, error: loadError, refresh } = usePoll(api.shares, 10000);
  const { busy, error, run } = useAction(refresh);
  const [name, setName] = useState("");
  const [kind, setKind] = useState<Share["kind"]>("live");
  const [target, setTarget] = useState("ingest");
  const [lifetime, setLifetime] = useState(0);

  const pickKind = (next: Share["kind"]) => {
    setKind(next);
    setTarget(next === "live" ? "ingest" : "");
  };
  const submit = async (ev: FormEvent) => {
    ev.preventDefault();
    const expires = lifetime && unixNow() + lifetime;
    if (await run(() => api.createShare({ name: name.trim(), kind, target: target.trim(), expires }))) setName("");
  };

  const base = status.share_base ?? `http://${window.location.hostname}:${status.public_port}`;
  const streams = [...new Set(["ingest", "player", ...status.live_paths.map((l) => l.path)])];

  return (
    <section className="card">
      <h2>Share links</h2>
      <p className="hint">
        Send a link and your friends can watch in their browser, no account needed. Whoever has the link can use it until
        it expires or you delete it.
      </p>
      {status.shares_local_only && (
        <p className="hint">
          So far these links only work on this computer.{" "}
          <a href={`${DOCS}sharing-beyond-your-computer`} target="_blank" rel="noreferrer">
            Open them to others
          </a>
        </p>
      )}
      <form className="form" onSubmit={submit}>
        <label>
          Name
          <input
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder="Movie night (your friends see this)"
            maxLength={64}
          />
        </label>
        <div className="form-row">
          <select aria-label="What to share" value={kind} onChange={(e) => pickKind(e.target.value as Share["kind"])}>
            <option value="live">a live stream</option>
            <option value="file">a file to watch or download</option>
            <option value="folder">a whole folder</option>
          </select>
          <select aria-label="How long" value={lifetime} onChange={(e) => setLifetime(Number(e.target.value))}>
            {LIFETIMES.map(([label, seconds]) => (
              <option key={seconds} value={seconds}>
                {label}
              </option>
            ))}
          </select>
        </div>
        <label>
          {kind === "live" && "Stream (“ingest” is OBS, “player” the built-in player)"}
          {kind === "file" && "File - pick one below or type its path in the media folder"}
          {kind === "folder" && "Folder - open one below, or leave this empty for the whole media folder"}
          <input
            value={target}
            onChange={(e) => setTarget(e.target.value)}
            list={kind === "live" ? "streams" : undefined}
            spellCheck={false}
          />
          <datalist id="streams">
            {streams.map((s) => (
              <option key={s} value={s} />
            ))}
          </datalist>
        </label>
        {kind !== "live" && (
          <FileBrowser
            key={kind}
            disabled={kind === "folder"}
            onPick={setTarget}
            onFolder={kind === "folder" ? setTarget : undefined}
          />
        )}
        <ErrorText>{error ?? loadError}</ErrorText>
        <div className="actions">
          <button className="btn btn-primary" type="submit" disabled={busy || !name.trim() || (kind !== "folder" && !target.trim())}>
            Create link
          </button>
        </div>
      </form>
      <ul className="list">
        {shares?.map((s) => {
          const expired = s.expires !== 0 && s.expires <= unixNow();
          const viewers = status.share_viewers[s.id] ?? 0;
          const link = base + s.path;
          return (
            <li key={s.id} className="item">
              <div className="item-head">
                <span className={`state-dot state-${viewers ? "running" : "stopped"}`} />
                <strong>{s.name}</strong>
                <span className="hint">
                  {KINDS[s.kind]} <span className="mono">{s.target || "(everything)"}</span>
                </span>
                {viewers > 0 && <span className="state-label">{viewers} watching</span>}
              </div>
              {expired ? (
                <p className="hint">Expired - the link no longer works.</p>
              ) : (
                <>
                  <CopyRow value={link} secret={s.id} copyLabel="Copy link" />
                  {s.kind === "live" && (
                    <details>
                      <summary>For VLC and other players</summary>
                      <CopyRow value={`${link}/index.m3u8`} secret={s.id} />
                    </details>
                  )}
                  {s.expires !== 0 && <p className="hint">Works until {new Date(s.expires * 1000).toLocaleString()}.</p>}
                </>
              )}
              <div className="actions">
                <button
                  type="button"
                  className="btn btn-small btn-danger"
                  disabled={busy}
                  onClick={() => (expired || confirm(`Delete the link "${s.name}"?`)) && run(() => api.deleteShare(s.id))}
                >
                  Delete
                </button>
              </div>
            </li>
          );
        })}
      </ul>
    </section>
  );
}
