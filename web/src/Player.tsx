import { useRef, useState } from "react";
import { api } from "./api";
import FileBrowser from "./FileBrowser";
import { useAction, usePoll } from "./hooks";
import { ErrorText } from "./ui";

/** Seeking restarts the encoder at a new place; wait until the slider rests. */
const SEEK_DELAY_MS = 400;

function clock(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  const two = (n: number) => String(n).padStart(2, "0");
  const hours = Math.floor(s / 3600);
  return `${hours ? `${hours}:` : ""}${hours ? two(Math.floor(s / 60) % 60) : Math.floor(s / 60)}:${two(s % 60)}`;
}

export default function Player({ hasScreen }: { hasScreen: boolean }) {
  const { data: status, error: loadError, refresh } = usePoll(api.playerStatus);
  const { busy, error, run } = useAction(refresh);
  const [wanted, setWanted] = useState<number | null>(null);
  const seekTimer = useRef(0);

  const seek = (position: number) => {
    setWanted(position);
    window.clearTimeout(seekTimer.current);
    seekTimer.current = window.setTimeout(async () => {
      await run(() => api.playerSeek(position));
      setWanted(null);
    }, SEEK_DELAY_MS);
  };

  /** Stop, or another file: a seek that is still waiting was meant for the old one. */
  const change = (fn: () => Promise<unknown>) => {
    window.clearTimeout(seekTimer.current);
    setWanted(null);
    return run(fn);
  };

  const monitor = status?.monitor ?? false;
  const position = wanted ?? status?.time_pos ?? 0;
  const duration = status?.duration ?? null;

  return (
    <section className="card">
      <div className="card-head">
        <h2>Player</h2>
        {status?.active && <span className="state-label">{status.paused ? "paused" : "on air"}</span>}
      </div>
      <ErrorText>{error ?? loadError ?? status?.error}</ErrorText>

      {status?.active ? (
        <>
          <div className="player-title" title={status.title ?? ""}>
            {status.title ?? status.source}
          </div>
          <div className="player-seek">
            <span className="mono">{clock(position)}</span>
            <input
              type="range"
              aria-label="Position"
              min={0}
              max={duration ?? position + 1}
              step={1}
              value={position}
              disabled={duration === null}
              onChange={(e) => seek(Number(e.target.value))}
            />
            <span className="mono">{duration === null ? "--:--" : clock(duration)}</span>
          </div>
          <div className="actions">
            <button
              type="button"
              className="btn btn-small btn-primary"
              onClick={() => run(status.paused ? api.playerResume : api.playerPause)}
              disabled={busy}
            >
              {status.paused ? "Resume" : "Pause"}
            </button>
            <button type="button" className="btn btn-small btn-danger" onClick={() => change(api.playerStop)} disabled={busy}>
              Stop
            </button>
          </div>
          {status.paused && (
            <p className="hint">After 10 seconds of pause the stream goes off the air. “Resume” brings it back.</p>
          )}
        </>
      ) : (
        <p className="hint">Pick a file and it goes live, as the stream “player”.</p>
      )}
      {hasScreen && (
        <label className="check">
          <input
            type="checkbox"
            checked={monitor}
            disabled={busy || !status}
            onChange={() => run(() => api.playerMonitor(!monitor))}
          />
          Also play it on this computer
        </label>
      )}
      <FileBrowser disabled={busy} onPick={(file) => change(() => api.playerPlay(file, monitor))} />
    </section>
  );
}
