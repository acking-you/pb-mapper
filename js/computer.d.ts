export interface ComputerOptions {
  /** Token from the local gateway. Keep it private. */
  token: string;
  /** Loopback only. Defaults to 47391. */
  port?: number;
  /** Total request deadline in milliseconds. Defaults to 90,000. */
  timeoutMs?: number;
}

export class ComputerError extends Error {
  constructor(kind: string, message: string, status?: number);
  readonly kind: string;
  /** HTTP status, or zero if no response arrived. */
  readonly status: number;
}

export interface Computer {
  id: string;
  name: string;
  source: "this" | "remembered" | "added";
  native: boolean;
  desktop: boolean;
  connected: boolean;
}

export interface PathSnapshot {
  attempt: string;
  policy: string;
  path: string | null;
  transport: string | null;
  family: string | null;
  local_loopback: boolean;
  direct: {
    lan_tcp_miss?: string;
    stage?: string;
    reason?: string;
    skipped?: string;
    origin?: string;
    retry_in_ms?: number;
  };
}

export type Participant = (PathSnapshot | { path: null }) & {
  id: string;
  tier: string;
  source: "viewer" | "agent_desktop" | "agent_native";
  generation: number;
  /** Unix milliseconds. */
  observed_at: number;
  age_ms: number;
  standby: PathSnapshot | null;
  previous: PathSnapshot | null;
  switch_reason: string | null;
};

/** A transient report of host input. Position is relative to its display. */
export interface AgentActivity {
  seq: number;
  source: "native" | "desktop";
  kind: "move" | "click" | "drag" | "scroll" | "typing" | "keys" | "accessibility" | "focus";
  position: { display: number; x: number; y: number; width: number; height: number } | null;
  participant: number | null;
  access_revision: number | null;
  age_ms: number;
}

export interface AgentControl {
  source: "agent_desktop" | "agent_native";
  observed_at: number;
  age_ms: number;
  revision: number;
  participant: number;
  role: "agent";
  phase: "watching" | "agent" | "owner" | "stopping" | "unconfirmed";
  owner: number | null;
  agent: number | null;
  outstanding: number;
  expires_in_secs: number;
  /** Measured at observed_at. Only the paired owner can resume input. */
  collaboration?: {
    remaining_secs: number;
    paused: "owner" | "input" | "expired" | "disconnected" | "network" | "display" |
      "secure_desktop" | "focus" | "confirmation" | "cleanup" | null;
    draining: boolean;
  };
}

export interface SessionState {
  agent_control?: AgentControl | null;
  agent_activity?: AgentActivity | null;
  state: "connected" | "idle";
  participants: Participant[];
  history: (Participant & { seq: number; closed: boolean; at: number })[];
  gap: boolean;
  sample_age_ms: number | null;
}

type Failed = { ok: false; error: { kind: string; message: string } };

export interface Check {
  ok: true;
  path: "native" | "desktop" | "none";
  native: { ok: true; os: string; hostname: string; version: string } | Failed;
  desktop: { ok: true } | Failed;
}

export interface Tool {
  name: string;
  description: string;
  inputSchema: Record<string, unknown>;
}

export interface ToolReply<Result = unknown> {
  ok: true;
  result: Result;
  text: string;
  /** Base64 data, without a data URL prefix. */
  images: { mime: string; data: string }[];
}

export interface Picture {
  capture: number;
  width: number;
  height: number;
  tier: "native" | "desktop";
  format: string;
  fallback: string | null;
}

export class ComputerClient {
  constructor(options: ComputerOptions);
  computers(): Promise<Computer[]>;
  tools(): Promise<Tool[]>;
  /** Local observations only. Does not open a connection or reset its idle timer. */
  sessionState(computer: string): Promise<SessionState>;
  /** Active probe. May open a connection and capture a picture. */
  check(computer: string): Promise<Check>;
  call(computer: string, tool: "computer_session_state"): Promise<ToolReply<SessionState>>;
  call(computer: string, tool: "screenshot", args?: Record<string, unknown>): Promise<ToolReply<Picture>>;
  /** Never retries a request. Do not replay writes after an uncertain outcome. */
  call<Result = unknown>(computer: string, tool: string, args?: Record<string, unknown>): Promise<ToolReply<Result>>;
}
