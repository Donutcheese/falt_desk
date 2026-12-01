import type { Tone } from "../../state/operational";

export function StatusDot({ tone }: { tone: Tone }) {
  return <i className={`signal-dot ${tone}`} aria-hidden="true" />;
}
