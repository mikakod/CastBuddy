import { api, StatusReply } from "./api";
import Destinations from "./Destinations";
import { useAction, usePoll } from "./hooks";
import Player from "./Player";
import Preview from "./Preview";
import ShareLinks from "./ShareLinks";
import Sources from "./Sources";
import StreamKeys from "./StreamKeys";
import { DOCS, ErrorText, Pill } from "./ui";

export default function App() {
  const { data: status, error, refresh } = usePoll(api.status);

  return (
    <div className="app">
      <header>
        <h1>
          Cast<span className="accent">Buddy</span>
        </h1>
        {status && !error && <Health status={status} onChanged={refresh} />}
      </header>
      <ErrorText>{error}</ErrorText>
      {status && (
        <>
          <main>
            <div className="col">
              <Preview live={status.live_paths} relayed={status.ingest_path} />
              <Sources inContainer={status.in_container} />
              <Player hasScreen={!status.in_container} />
            </div>
            <div className="col">
              <ShareLinks status={status} />
              <StreamKeys live={status.live_paths.map((l) => l.path)} />
              <Destinations destinations={status.destinations} onChanged={refresh} />
            </div>
          </main>
          <footer className="hint">
            CastBuddy {status.version} · settings are in <code>castbuddy.toml</code> ·{" "}
            <a href={DOCS} target="_blank" rel="noreferrer">
              Help
            </a>
          </footer>
        </>
      )}
    </div>
  );
}

/** What is going on, what needs attention, and the button that fixes most of it. */
function Health({ status, onChanged }: { status: StatusReply; onChanged: () => void }) {
  const { busy, error, run } = useAction(onChanged);
  const live = status.live_paths.map((l) => l.path);
  const viewers = status.live_paths.reduce((sum, l) => sum + l.viewers, 0);

  const restart = () => {
    if (!live.length || confirm("Restart MediaMTX? This interrupts every running stream for a few seconds.")) {
      void run(api.restartMediamtx);
    }
  };
  return (
    <>
      <div className="pills">
        <Pill tone={status.mediamtx_reachable ? "ok" : "bad"}>
          MediaMTX {status.mediamtx_reachable ? "is running" : "is down"}
        </Pill>
        <Pill tone={live.length ? "ok" : "off"}>{live.length ? `Live: ${live.join(", ")}` : "Nothing live"}</Pill>
        {viewers > 0 && <Pill tone="ok">{viewers === 1 ? "1 viewer" : `${viewers} viewers`}</Pill>}
        {status.mediamtx_mode === "managed" && (
          <button
            type="button"
            className="btn btn-small"
            title="Applies changes to castbuddy.toml and renewed certificates"
            onClick={restart}
            disabled={busy}
          >
            {busy ? "Restarting…" : "Restart MediaMTX"}
          </button>
        )}
      </div>
      <div className="alerts">
        {status.mediamtx_error && (
          <div className="alert alert-bad" role="alert">
            <strong>Streaming does not work right now.</strong> {status.mediamtx_error}
          </div>
        )}
        {error && error !== status.mediamtx_error && (
          <div className="alert alert-bad" role="alert">
            {error}
          </div>
        )}
        {status.warnings.map((w) => (
          <div key={w} className="alert">
            {w}
          </div>
        ))}
      </div>
    </>
  );
}
