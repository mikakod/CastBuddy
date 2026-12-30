import { FormEvent, useState } from "react";
import { api, SourcesReply } from "./api";
import { useAction, usePoll } from "./hooks";
import { CopyRow, DOCS, ErrorText } from "./ui";

const REACH: Record<SourcesReply["guest_reach"], string | null> = {
  local: "So far these keys only work on this computer.",
  network: "These keys work in your own network, unencrypted.",
  internet: null,
  unknown: null,
};

export default function StreamKeys({ live }: { live: string[] }) {
  const { data: keys, error: loadError, refresh } = usePoll(api.publishKeys, 10000);
  const { data: sources } = usePoll(api.sources, 15000);
  const { busy, error, run } = useAction(refresh);
  const [name, setName] = useState("");
  const reach = sources && REACH[sources.guest_reach];

  const submit = async (ev: FormEvent) => {
    ev.preventDefault();
    if (await run(() => api.createPublishKey(name.trim()))) setName("");
  };

  return (
    <section className="card">
      <h2>Stream keys</h2>
      <p className="hint">
        Let somebody else stream to you. Every key has its own stream and can be taken back at any time, which also ends
        a stream that is running.
      </p>
      {reach && (
        <p className="hint">
          {reach}{" "}
          <a href={`${DOCS}guests-streaming-in`} target="_blank" rel="noreferrer">
            Let guests in over the internet
          </a>
        </p>
      )}
      <form className="form-row" onSubmit={submit}>
        <input
          aria-label="Name of the new key"
          placeholder="Who is it for?"
          value={name}
          onChange={(e) => setName(e.target.value)}
          maxLength={64}
        />
        <button className="btn btn-primary" type="submit" disabled={busy || !name.trim()}>
          Create key
        </button>
      </form>
      <ErrorText>{error ?? loadError}</ErrorText>
      <ul className="list">
        {keys?.map((k) => {
          const onAir = live.includes(k.path);
          return (
            <li key={k.id} className="item">
              <div className="item-head">
                <span className={`state-dot state-${onAir ? "running" : "stopped"}`} />
                <strong>{k.name}</strong>
                <span className="hint mono">{k.path}</span>
                <span className="state-label">{!k.enabled ? "switched off" : onAir ? "on air" : "ready"}</span>
              </div>
              {k.enabled && (
                <>
                  <CopyRow label="Server" value={k.obs_server} />
                  <CopyRow label="Stream key" value={k.obs_key} secret={k.key} />
                  <details>
                    <summary>For ffmpeg or VLC</summary>
                    <CopyRow value={k.obs_url} secret={k.key} />
                  </details>
                  <p className="hint">In OBS, leave “Use authentication” unchecked: the stream key contains everything.</p>
                </>
              )}
              <div className="actions">
                <button
                  type="button"
                  className={`btn btn-small${k.enabled ? "" : " btn-primary"}`}
                  disabled={busy}
                  onClick={() => run(() => (k.enabled ? api.disablePublishKey(k.id) : api.enablePublishKey(k.id)))}
                >
                  {k.enabled ? "Switch off" : "Switch on"}
                </button>
                <button
                  type="button"
                  className="btn btn-small btn-danger"
                  disabled={busy}
                  onClick={() => confirm(`Delete the key "${k.name}"?`) && run(() => api.deletePublishKey(k.id))}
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
