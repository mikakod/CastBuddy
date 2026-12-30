import { useEffect, useState } from "react";
import { api, BrowseReply } from "./api";
import { useAction } from "./hooks";
import { ErrorText } from "./ui";

/** Folders and media files below the media folder. */
export default function FileBrowser(props: {
  /** `file` is relative to the media folder. */
  onPick: (file: string) => void;
  onFolder?: (dir: string) => void;
  disabled?: boolean;
}) {
  const { onPick, onFolder, disabled } = props;
  const [listing, setListing] = useState<BrowseReply | null>(null);
  const { error, run } = useAction();

  const open = (dir: string) =>
    run(async () => {
      const found = await api.playerBrowse(dir);
      setListing(found);
      onFolder?.(found.dir);
    });
  useEffect(() => void open(""), []);

  const inside = (name: string) => (listing?.dir ? `${listing.dir}/${name}` : name);
  return (
    <div className="browser">
      <div className="browser-head">
        <span className="mono">/{listing?.dir}</span>
        <button type="button" className="btn btn-small" onClick={() => open(listing?.dir ?? "")}>
          Refresh
        </button>
      </div>
      <ErrorText>{error}</ErrorText>
      <ul className="browser-list">
        {listing?.parent != null && (
          <li>
            <button type="button" onClick={() => open(listing.parent!)}>
              ↩ up
            </button>
          </li>
        )}
        {listing?.entries.map((e) => (
          <li key={e.name}>
            {e.is_dir ? (
              <button type="button" onClick={() => open(inside(e.name))}>
                📁 {e.name}
              </button>
            ) : (
              <button type="button" disabled={disabled} onClick={() => onPick(inside(e.name))}>
                🎞 {e.name}
              </button>
            )}
          </li>
        ))}
        {listing && listing.entries.length === 0 && <li className="hint">No media files here.</li>}
      </ul>
    </div>
  );
}
