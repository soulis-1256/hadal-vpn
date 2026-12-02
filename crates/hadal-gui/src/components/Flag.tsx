import Globe from "lucide-solid/icons/globe";
import { createSignal, Show } from "solid-js";

export type FlagSize = "sm" | "md" | "lg";

const CODE_ALIASES: Record<string, string> = {
  UK: "GB",
  EL: "GR",
};

export function normalizeFlagCode(raw?: string | null): string {
  const cleaned = (raw ?? "").trim().toUpperCase();
  if (!/^[A-Z]{2}$/.test(cleaned)) return "";
  return CODE_ALIASES[cleaned] ?? cleaned;
}

interface FlagProps {
  code?: string | null;
  title?: string;
  size?: FlagSize;
  class?: string;
}

export function Flag(props: FlagProps) {
  const [failedCode, setFailedCode] = createSignal<string | null>(null);
  const norm = () => normalizeFlagCode(props.code);
  const isFallback = () => !norm() || failedCode() === norm();
  const sizeClass = () => `flag-${props.size ?? "md"}`;
  const label = () => props.title || norm() || "Global";

  return (
    <Show
      when={!isFallback()}
      fallback={
        <span
          class={`flag-badge flag-fallback ${sizeClass()} ${props.class ?? ""}`.trim()}
          title={label()}
          aria-label={label()}
          role="img"
        >
          <Globe size={13} strokeWidth={2} aria-hidden="true" />
        </span>
      }
    >
      <img
        class={`flag-badge flag-img ${sizeClass()} ${props.class ?? ""}`.trim()}
        src={`/flags/${norm()}.svg`}
        alt={label()}
        title={label()}
        loading="lazy"
        decoding="async"
        onError={() => setFailedCode(norm())}
      />
    </Show>
  );
}
