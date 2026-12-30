import { FormEvent, useState } from "react";
import { api, DestinationInput, DestinationStatus } from "./api";
import { useAction } from "./hooks";
import { ErrorText } from "./ui";

const EMPTY: DestinationInput = { name: "", url: "", key: "" };

const PRESETS: [string, string][] = [
  ["YouTube", "rtmps://a.rtmps.youtube.com:443/live2"],
  ["Twitch", "rtmp://live.twitch.tv/app"],
];

const STATES: Record<DestinationStatus["state"], string> = {
  running: "on air",
  connecting: "connecting",
  waiting: "waiting for a stream",
  backoff: "retrying",
  stopped: "off",
};

export default function Destinations(props: { destinations: DestinationStatus[]; onChanged: () => void }) {
  const { destinations, onChanged } = props;
  const { busy, error, run } = useAction(onChanged);
  const [input, setInput] = useState(EMPTY);
  const [editing, setEditing] = useState<DestinationStatus | null>(null);
  const [showKey, setShowKey] = useState(false);

  const edit = (d: DestinationStatus | null) => {
    setEditing(d);
    setInput(d ? { name: d.name, url: d.url, key: d.key } : EMPTY);
    setShowKey(false);
  };
  const submit = async (ev: FormEvent) => {
    ev.preventDefault();
    const save = () => (editing ? api.updateDestination(editing.id, input) : api.createDestination(input));
    if (await run(save)) edit(null);
  };
  const set = (part: Partial<DestinationInput>) => setInput({ ...input, ...part });

  return (
    <section className="card">
      <h2>Restream to</h2>
      <p className="hint">Whatever is live is also sent to every place that is switched on here.</p>
      <ul className="list">
        {destinations.map((d) => (
          <li key={d.id} className="item">
            <div className="item-head">
              <span className={`state-dot state-${d.state}`} />
              <strong>{d.name}</strong>
              <span className="hint mono">{d.shown_url}</span>
              <span className="state-label">{STATES[d.state]}</span>
            </div>
            <ErrorText>{d.last_error}</ErrorText>
            <div className="actions">
              <button
                type="button"
                className={`btn btn-small${d.enabled ? "" : " btn-primary"}`}
                disabled={busy}
                onClick={() => run(() => (d.enabled ? api.disableDestination(d.id) : api.enableDestination(d.id)))}
              >
                {d.enabled ? "Switch off" : "Switch on"}
              </button>
              <button type="button" className="btn btn-small" onClick={() => edit(d)}>
                Edit
              </button>
              <button
                type="button"
                className="btn btn-small btn-danger"
                disabled={busy}
                onClick={async () => {
                  if (confirm(`Delete "${d.name}"?`) && (await run(() => api.deleteDestination(d.id)))) {
                    if (editing?.id === d.id) edit(null);
                  }
                }}
              >
                Delete
              </button>
            </div>
            {d.logs.length > 0 && (
              <details>
                <summary>Log</summary>
                <pre className="log">{d.logs.join("\n")}</pre>
              </details>
            )}
          </li>
        ))}
      </ul>

      <form className="form" onSubmit={submit}>
        <h3>{editing ? `Edit ${editing.name}` : "Add a destination"}</h3>
        <div className="actions">
          {PRESETS.map(([name, url]) => (
            <button key={name} type="button" className="btn btn-small" onClick={() => set({ url, name: input.name || name })}>
              {name}
            </button>
          ))}
        </div>
        <label>
          Name
          <input value={input.name} onChange={(e) => set({ name: e.target.value })} maxLength={64} required />
        </label>
        <label>
          Server
          <input
            value={input.url}
            onChange={(e) => set({ url: e.target.value })}
            placeholder="rtmps://… or rtmp://…"
            spellCheck={false}
            required
          />
        </label>
        <label>
          Stream key
          <span className="with-button">
            <input
              type={showKey ? "text" : "password"}
              value={input.key}
              onChange={(e) => set({ key: e.target.value })}
              autoComplete="off"
              spellCheck={false}
            />
            <button type="button" className="btn btn-small" onClick={() => setShowKey(!showKey)}>
              {showKey ? "Hide" : "Show"}
            </button>
          </span>
        </label>
        <ErrorText>{error}</ErrorText>
        <div className="actions">
          <button className="btn btn-primary" type="submit" disabled={busy}>
            {editing ? "Save" : "Add"}
          </button>
          {editing && (
            <button type="button" className="btn" onClick={() => edit(null)}>
              Cancel
            </button>
          )}
        </div>
      </form>
    </section>
  );
}
