import { api } from "./api";
import { usePoll } from "./hooks";
import { CopyRow, DOCS, ErrorText } from "./ui";

export default function Sources({ inContainer }: { inContainer: boolean }) {
  // Rarely changes, but does when castbuddy.toml was edited.
  const { data: sources, error } = usePoll(api.sources, 15000);
  const { data: vlc } = usePoll(api.vlcCommand, 15000);
  // Unencrypted streams have to come from the same machine then, and that is
  // the container.
  const encryptedOnly = inContainer && sources?.guest_reach === "internet";

  return (
    <section className="card">
      <h2>Go live</h2>
      <h3>OBS on this computer</h3>
      <p className="hint">Settings → Stream → Service: Custom…</p>
      <ErrorText>{error}</ErrorText>
      {sources && !encryptedOnly && (
        <>
          <CopyRow label="Server" value={sources.obs_url} />
          <CopyRow label="Stream key" value={sources.obs_key} />
          <p className="hint">
            Tip: a keyframe interval of 2 s (Settings → Output → Advanced) more than halves the delay for your viewers.
          </p>
          {inContainer && sources.guest_reach === "local" && (
            <p className="hint">
              CastBuddy runs in a container that OBS cannot reach yet.{" "}
              <a href={`${DOCS}obs-and-the-container`} target="_blank" rel="noreferrer">
                Open the port
              </a>
            </p>
          )}
        </>
      )}
      {encryptedOnly && (
        <p className="hint">
          CastBuddy runs in a container and lets guests in over the internet, so it only takes encrypted streams from
          outside. Create a key for yourself under “Stream keys” and enter its two fields in OBS.
        </p>
      )}
      {!encryptedOnly && (
        <details>
          <summary>VLC: stream a file without hearing it yourself</summary>
          {vlc && (
            <>
              <CopyRow value={vlc.command} copyLabel="Copy command" />
              <p className="hint">{vlc.note} Put in the path of your own file.</p>
            </>
          )}
        </details>
      )}
      <p className="hint">No extra software: pick a file in the player below.</p>
    </section>
  );
}
