import { ReactNode, useState } from "react";

export const DOCS = "https://github.com/mikakod/CastBuddy#";

export function Pill({ tone, children }: { tone: "ok" | "off" | "bad"; children: ReactNode }) {
  return (
    <span className={`pill pill-${tone}`}>
      <span className="dot" />
      {children}
    </span>
  );
}

export function ErrorText({ children }: { children: ReactNode }) {
  return children ? (
    <div className="error-text" role="alert">
      {children}
    </div>
  ) : null;
}

export function CopyButton({ text, label = "Copy" }: { text: string; label?: string }) {
  const [done, setDone] = useState(false);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      window.prompt("Copy this:", text); // browser refused
    }
    setDone(true);
    window.setTimeout(() => setDone(false), 1200);
  };
  return (
    <button type="button" className="btn btn-small" onClick={copy}>
      {done ? "Copied!" : label}
    </button>
  );
}

/** A line to copy. A `secret` in it stays hidden until asked for: whoever
 *  streams their screen would otherwise show it to everybody. */
export function CopyRow(props: { label?: string; value: string; secret?: string; copyLabel?: string }) {
  const { label, value, secret, copyLabel } = props;
  const [shown, setShown] = useState(false);
  return (
    <div className="copy-row">
      {label && <span className="hint copy-label">{label}</span>}
      <code>{secret && !shown ? value.replaceAll(secret, "••••••••") : value}</code>
      {secret && (
        <button type="button" className="btn btn-small" onClick={() => setShown(!shown)}>
          {shown ? "Hide" : "Show"}
        </button>
      )}
      <CopyButton text={value} label={copyLabel} />
    </div>
  );
}
