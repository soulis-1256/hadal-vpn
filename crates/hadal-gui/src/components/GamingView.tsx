import SplitIcon from "lucide-solid/icons/git-branch";
import Zap from "lucide-solid/icons/zap";
import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from "solid-js";
import type {
  Cluster,
  DaemonStatus,
  EndpointCandidate,
  GameProfile,
  GamingRunMode,
  GamingScanReport,
} from "../types";
import { attachMiddleClickScroll, type MiddleClickScrollHandle } from "../utils/middleClickScroll";
import { Flag } from "./Flag";
import { FullPageHeader } from "./FullPageHeader";
import { Select, type SelectOption } from "./Select";
import { Toggle } from "./Toggle";

interface GamingViewProps {
  games: GameProfile[];
  clusters: Cluster[];
  favoriteGame: string;
  favoriteRegion: string;
  gameOnlyRouting: boolean;
  runMode: GamingRunMode;
  connectingTarget: EndpointCandidate | null;
  daemonStatus: DaemonStatus;
  report: GamingScanReport | null;
  animClass: string;
  onBack: () => void;
  onMinimize?: () => void;
  onUpdateGameSettings: (game: string, region: string, gameOnly: boolean) => void;
  onScan: (gameId: string, regionId: string, customHost: string | null) => void;
  onConnectBest: (
    gameId: string,
    regionId: string,
    customHost: string | null,
    gameOnly: boolean,
  ) => void;
  onConnectCandidate: (cand: EndpointCandidate, report: GamingScanReport) => void;
  onHoverCluster: (clusterId: string | null) => void;
}

export function GamingView(props: GamingViewProps) {
  const [selectedGame, setSelectedGame] = createSignal(props.favoriteGame || "fortnite");
  const [selectedRegion, setSelectedRegion] = createSignal(props.favoriteRegion || "eu-de");
  const [customHost, setCustomHost] = createSignal("");
  let bodyRef: HTMLDivElement | undefined;
  let middleScroll: MiddleClickScrollHandle | undefined;

  onMount(() => {
    if (bodyRef) middleScroll = attachMiddleClickScroll(bodyRef);
  });
  onCleanup(() => {
    middleScroll?.cleanup();
  });

  createEffect(() => {
    setSelectedGame(props.favoriteGame || "fortnite");
    setSelectedRegion(props.favoriteRegion || "eu-de");
  });

  const activeGame = createMemo(
    () => props.games.find((g) => g.id === selectedGame()) ?? props.games[0],
  );

  const activeRegion = createMemo(() => {
    const game = activeGame();
    if (!game) return undefined;
    return game.regions.find((r) => r.id === selectedRegion()) ?? game.regions[0];
  });

  const gameOptions = createMemo<SelectOption[]>(() =>
    props.games.map((g) => ({ value: g.id, label: g.name })),
  );

  const regionOptions = createMemo<SelectOption[]>(() =>
    (activeGame()?.regions ?? []).map((r) => ({
      value: r.id,
      label: r.label,
      group: r.group,
    })),
  );

  const targetHostDisplay = createMemo(() => {
    const custom = customHost().trim();
    if (custom.length > 0) return custom;
    return activeRegion()?.ping_host ?? "ping-de.ds.on.epicgames.com";
  });

  const isBusy = () => props.runMode !== "idle";
  const isScanning = () => props.runMode === "scan" || props.runMode === "best_scanning";
  const isConnectingBest = () => props.runMode === "best_connecting";

  const countryCodeByCluster = createMemo(() => {
    const map = new Map<string, string>();
    for (const c of props.clusters) {
      if (c.countryCode) map.set(c.id, c.countryCode);
    }
    return map;
  });

  function countryCodeFor(cand: EndpointCandidate): string {
    const fromCluster = countryCodeByCluster().get(cand.cluster_id);
    if (fromCluster) return fromCluster;
    const prefix = cand.domain.split("-")[0] ?? "";
    return /^[a-zA-Z]{2}$/.test(prefix) ? prefix.toUpperCase() : "";
  }

  function matchesActiveTunnel(cand: EndpointCandidate, idx: number): boolean {
    const st = props.daemonStatus;
    if (st.state !== "protected") return false;
    const activeIp = st.endpoint?.split(":")[0];
    if (activeIp) return activeIp === cand.endpoint_ip;
    return st.cluster_id === cand.cluster_id && idx === 0;
  }

  const displayedCandidates = createMemo(() => {
    const r = props.report;
    if (!r) return [];
    const verified = r.candidates.filter((c) => c.verified_tunnel_ms !== null);
    return verified.length > 0 ? verified : r.candidates;
  });

  const showingEstimatesOnly = createMemo(() => {
    const list = displayedCandidates();
    if (isScanning() || list.length === 0) return false;
    return list.every((c) => c.verified_tunnel_ms === null);
  });

  function handleGameChange(gameId: string) {
    setSelectedGame(gameId);
    const nextGame = props.games.find((g) => g.id === gameId);
    const nextRegion =
      nextGame?.regions.find((r) => r.id === selectedRegion())?.id ??
      nextGame?.regions[0]?.id ??
      selectedRegion();
    setSelectedRegion(nextRegion);
    props.onUpdateGameSettings(gameId, nextRegion, props.gameOnlyRouting);
  }

  function handleRegionChange(regionId: string) {
    setSelectedRegion(regionId);
    props.onUpdateGameSettings(selectedGame(), regionId, props.gameOnlyRouting);
  }

  return (
    <div style={{ display: "flex", "flex-direction": "column", height: "100%" }}>
      <FullPageHeader
        kicker="Route Tournament"
        title="Gaming Boost"
        onBack={props.onBack}
        onMinimize={props.onMinimize}
      />

      <div ref={bodyRef} class={`full-body ${props.animClass}`}>
        <div class="select-row-scope">
          <Select
            value={selectedGame()}
            options={gameOptions()}
            placeholder="Game"
            onChange={handleGameChange}
          />
          <Select
            value={activeRegion()?.id ?? selectedRegion()}
            options={regionOptions()}
            placeholder="Game Region"
            onChange={handleRegionChange}
          />
        </div>

        <input
          type="text"
          class="txt-in"
          placeholder="Custom server host or IP (optional)"
          value={customHost()}
          onInput={(e) => setCustomHost(e.currentTarget.value)}
        />

        <div class="menu-grp" style={{ "margin-bottom": "10px" }}>
          <div style={{ display: "flex", "align-items": "center" }}>
            <div
              class="ico-wrap"
              style={{
                width: "34px",
                height: "34px",
                "border-radius": "10px",
                display: "grid",
                "place-items": "center",
                background: "rgba(255,255,255,0.06)",
                color: "var(--ok)",
                "margin-left": "13px",
                flex: "none",
              }}
            >
              <SplitIcon size={15} strokeWidth={2} />
            </div>
            <div style={{ flex: 1, "min-width": 0 }}>
              <Toggle
                title="Game-Only Split"
                description="Route only game traffic through VPN"
                checked={props.gameOnlyRouting}
                onChange={(next) =>
                  props.onUpdateGameSettings(selectedGame(), selectedRegion(), next)
                }
              />
            </div>
          </div>
        </div>

        <div class="dual">
          <button
            type="button"
            class="btn-surf"
            data-spot=""
            disabled={isBusy()}
            onClick={() =>
              props.onScan(
                selectedGame(),
                activeRegion()?.id ?? selectedRegion(),
                customHost().trim() || null,
              )
            }
          >
            {props.runMode === "scan" ? "Scanning…" : "Scan"}
          </button>

          <button
            type="button"
            class="btn-pri"
            data-spot=""
            disabled={isBusy()}
            onClick={() =>
              props.onConnectBest(
                selectedGame(),
                activeRegion()?.id ?? selectedRegion(),
                customHost().trim() || null,
                props.gameOnlyRouting,
              )
            }
          >
            {props.runMode === "best_scanning"
              ? "Scanning…"
              : props.runMode === "best_connecting"
                ? "Connecting…"
                : "Connect Best"}
          </button>
        </div>

        <Show when={isScanning()}>
          <div class="scan-track">
            <div class="scan-bar" />
          </div>
          <div class="empty-card scan-status">
            <div class="scan-line">
              {props.runMode === "best_scanning"
                ? `Finding best route for ${activeGame()?.name ?? "game"}…`
                : `Testing ${activeGame()?.name ?? "game"} servers…`}
            </div>
            <div class="scan-host mono">{targetHostDisplay()}</div>
          </div>
        </Show>

        <Show when={isConnectingBest() && props.connectingTarget}>
          {(target) => {
            const rtt = () => target().verified_tunnel_ms ?? target().estimated_total_ms;
            const prefix = () => (target().verified_tunnel_ms !== null ? "" : "~");
            return (
              <>
                <div class="scan-track">
                  <div class="scan-bar" />
                </div>
                <div class="best-banner connecting" role="status">
                  <div class="best-ico">
                    <Zap size={15} strokeWidth={2.2} />
                  </div>
                  <div class="best-copy">
                    <b>Connecting to #1 {target().location}</b>
                    <small>
                      {prefix()}
                      {rtt().toFixed(1)} ms · {target().endpoint_ip}
                    </small>
                  </div>
                </div>
              </>
            );
          }}
        </Show>

        <Show when={!isScanning() && !props.report}>
          <div class="empty-card scan-status">
            <div class="scan-line">Press Scan to test server ping</div>
            <div class="scan-host mono">{targetHostDisplay()}</div>
          </div>
        </Show>

        <Show when={!isScanning() && props.report}>
          {(report) => {
            const list = () => displayedCandidates();
            const baseAvg = () => report().baseline_direct?.avg_ms;
            const activeCand = () => list().find((c, i) => matchesActiveTunnel(c, i));
            const isConnectedVpn = () => props.daemonStatus.state === "protected";
            const compareLabel = () => (isConnectedVpn() ? "With VPN" : "Best VPN");
            const compareMs = () => {
              if (isConnectedVpn()) {
                const matched = activeCand();
                if (matched?.verified_tunnel_ms !== null && matched?.verified_tunnel_ms !== undefined) {
                  return matched.verified_tunnel_ms;
                }
                const live = report().active_tunnel_ping?.avg_ms;
                if (live !== undefined) return live;
              }
              const best = list()[0];
              return best ? (best.verified_tunnel_ms ?? best.estimated_total_ms) : undefined;
            };
            const deltaMs = () => {
              const base = baseAvg();
              const cmp = compareMs();
              return base !== undefined && cmp !== undefined ? cmp - base : null;
            };
            return (
              <div class="list-fade">
                <div class="ping-strip">
                  <div class="ping-cell">
                    <span>Without VPN</span>
                    <b>
                      {baseAvg() !== undefined ? `${baseAvg()!.toFixed(1)} ms` : "Unavailable"}
                    </b>
                  </div>
                  <Show when={compareMs() !== undefined}>
                    <div class="ping-cell right">
                      <span>{compareLabel()}</span>
                      <b>
                        {compareMs()!.toFixed(1)} ms
                        <Show when={deltaMs() !== null}>
                          <em class={deltaMs()! <= 0 ? "good" : "warn"}>
                            {deltaMs()! > 0 ? "+" : ""}
                            {deltaMs()!.toFixed(1)}
                          </em>
                        </Show>
                      </b>
                    </div>
                  </Show>
                </div>

                <Show when={showingEstimatesOnly()}>
                  <div class="wan-hint">
                    Showing estimated pings — live server testing is unavailable right now
                  </div>
                </Show>

                <For each={list()}>
                  {(cand, idx) => {
                    const hasVerified = () => cand.verified_tunnel_ms !== null;
                    const rttMs = () => cand.verified_tunnel_ms ?? cand.estimated_total_ms;
                    const loss = () => cand.verified_loss_pct ?? 0;
                    const hasLoss = () => loss() > 0;
                    const isConnected = () => matchesActiveTunnel(cand, idx());
                    const msColor = () => {
                      if (isConnected() || hasLoss()) return "#ffb547";
                      if (idx() === 0) return "#3ee6d0";
                      return "var(--ink)";
                    };
                    const subColor = () => {
                      if (isConnected() || hasLoss()) return "#ffb547";
                      if (!hasVerified()) return "#8fb3ff";
                      return "var(--mute)";
                    };
                    const subText = () => {
                      if (isConnected()) {
                        return hasLoss() ? `${loss()}% loss` : "Connected";
                      }
                      if (hasLoss()) return `${loss()}% loss`;
                      if (!hasVerified()) return "estimated";
                      return cand.load !== null ? `${cand.load}% load` : "";
                    };
                    return (
                      <button
                        type="button"
                        class="cand"
                        data-spot=""
                        data-best={idx() === 0 ? "true" : "false"}
                        data-active={isConnected() ? "true" : "false"}
                        disabled={isBusy()}
                        onMouseEnter={() => props.onHoverCluster(cand.cluster_id)}
                        onMouseLeave={() => props.onHoverCluster(null)}
                        onClick={() => props.onConnectCandidate(cand, report())}
                      >
                        <span class="rk">#{idx() + 1}</span>
                        <Flag code={countryCodeFor(cand)} title={cand.country} size="sm" />
                        <div class="m">
                          <b>
                            <span class="cand-loc">{cand.location}</span>
                          </b>
                          <small>{cand.endpoint_ip}</small>
                        </div>
                        <div class="ms">
                          <span style={{ color: msColor() }}>
                            {hasVerified() ? "" : "~"}
                            {rttMs().toFixed(1)} ms
                          </span>
                          <Show when={subText().length > 0}>
                            <small style={{ color: subColor() }}>{subText()}</small>
                          </Show>
                        </div>
                      </button>
                    );
                  }}
                </For>
              </div>
            );
          }}
        </Show>
      </div>
    </div>
  );
}
