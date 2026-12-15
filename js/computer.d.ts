export interface ComputerOptions {
  /** Token from the local gateway. Keep it private. */
  token: string;
  /** Loopback only. Defaults to 47391. */
  port?: number;
  /** Request deadline in ms, refreshed on file progress. Defaults to 90,000. */
  timeoutMs?: number;
}

export class ComputerError extends Error {
  constructor(kind: string, message: string, status?: number);
  readonly kind: string;
  /** HTTP status, or zero if no response arrived. */
  readonly status: number;
  /** Retained even on a lost reply to a write. */
  readonly actionId?: string;
  readonly receipt?: ActionReceipt;
}

export interface Computer {
  id: string;
  name: string;
  source: "this" | "remembered" | "added";
  native: boolean;
  desktop: boolean;
  connected: boolean;
  recovery?: Recovery;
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

export interface ControlLimits {
  total: number;
  humans: number;
  agents: number;
}

export interface Operator {
  participant: number;
  kind: "human" | "agent";
  owner: boolean;
  connected: boolean;
  position: AgentActivity["position"];
  activity: AgentActivity | null;
}

export interface Roster {
  seq: number;
  limits: ControlLimits;
  operators: Operator[];
}

export interface OperatorView {
  me: number | null;
  roster: Roster;
}

/** All layers are on by default. The picture itself is never changed. */
export interface OperatorOverlayOptions {
  showSelf?: boolean;
  labels?: boolean;
  coordinates?: boolean;
  activity?: boolean;
  /** Time since the roster was received, in addition to each action's age. */
  elapsedMs?: number;
}

/** Transparent SVG for a full display, or null if there is nothing to draw.
 * Renders locally without the addon or a gateway request. */
export function renderOperatorOverlay(
  view: OperatorView,
  picture: Pick<Picture, "full_display" | "width" | "height">,
  options?: OperatorOverlayOptions,
): string | null;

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

export interface Observation {
  observed_at: number;
  age_ms: number;
}

export interface Application extends Observation {
  source: "caller_report";
  state: "available" | "timeout" | "unreachable";
}

export interface Recovery extends Observation {
  source: "controller";
  picture: "never" | "waiting" | "recent" | "last_picture" | "unavailable" | "secure_desktop" | "revoked";
  last_picture: (Observation & { source: "agent_desktop" | "agent_native" }) | null;
  application: Application | null;
  /** Separate from path cooldowns and system lock policy. */
  native_retry_in_ms: number | null;
  native_idle_in_ms: number | null;
  desktop_idle_in_ms: number | null;
  idle_sweep_ms: number | null;
}

export interface SessionState extends Observation {
  source: "controller";
  recovery: Recovery | null;
  operators?: (OperatorView & Observation & { source: "viewer" | "agent_desktop" | "agent_native" }) | null;
  agent_control?: AgentControl | null;
  agent_activity?: AgentActivity | null;
  state: "connected" | "idle";
  participants: Participant[];
  history: (Participant & { seq: number; closed: boolean; at: number })[];
  gap: boolean;
  sample_age_ms: number | null;
}

type Failed = { ok: false; error: { kind: string; message: string } };

export interface Check extends Observation {
  source: "active_check";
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
  observed_at: number;
  source: "native" | "desktop";
  age_ms: number;
  frame_age_ms: number;
  fresh: boolean;
  /** Full display ID. Missing for crops and earlier gateways. */
  full_display?: number | null;
  display_generation: number | null;
  access_revision: number | null;
  width: number;
  height: number;
  tier: "native" | "desktop";
  format: string;
  fallback: string | null;
}

export interface ActionReceipt {
  progress?: { total: number; completed: number; failed_step?: number; cause?: string };
  action_id: string;
  status: "not_sent" | "accepted" | "verified" | "unknown" | "partial" | "revoked" | "stale_capture";
  in_progress: boolean;
  tier: "native" | "desktop" | null;
  failure_kind: string | null;
  source: "controller";
  observed_at: number;
  age_ms: number;
}

export type InputTool = "tap" | "swipe" | "shortcut" | "nav" | "run_steps" | "click" | "drag" | "move_pointer" | "scroll" | "type_text" | "press_keys" | "ui_action";

export type MouseButton = "left" | "middle" | "right";
/** All positions and swipe distances are fractions of the current image. */
export type Step =
  | { op: "tap"; x: number; y: number; button?: MouseButton; count?: 1 | 2 | 3 }
  | { op: "move"; x: number; y: number }
  | { op: "drag"; from_x: number; from_y: number; to_x: number; to_y: number; button?: MouseButton }
  | { op: "swipe"; direction: "up" | "down" | "left" | "right"; x?: number; y?: number; distance?: number }
  | { op: "scroll"; x?: number; y?: number; dx?: number; dy?: number }
  | { op: "nav"; key: "back" | "home" | "recents" }
  | { op: "shortcut"; key: "copy" | "cut" | "paste" | "select_all" | "undo" | "redo" | "find" | "save" | "switch_window" | "new_tab" | "close_tab" }
  | { op: "keys"; chord: string }
  | { op: "type"; text: string }
  | { op: "wait"; ms: number };

export type Sender = "host" | "controller" | "agent";
export interface SharedText { sender: Sender; text: string; seq: number }
export interface SharedFile { id: string; name: string; size: number; sender: Sender; sha256: string }
export interface Exchange {
  session: string;
  revision: number;
  messages: SharedText[];
  files: SharedFile[];
  clipboard: SharedText | null;
  ssh: boolean;
}

export interface SshMapping {
  host: "127.0.0.1";
  port: number;
  login: string | null;
  command: string;
  /** Zero means the mapping has no connection deadline. */
  connect_within_secs: number;
}

export interface SshProfile {
  profile: { fingerprint: string; session: string; listening: boolean; login: string | null };
  connection: { alias: string; command: string; config: string; login: string } | null;
  tier: string;
}

export interface ActionOptions extends Record<string, unknown> {
  action_id?: string;
  capture?: number;
  screenshot?: boolean;
  /** Deadline for observations only. Defaults to 5000 ms. */
  wait_ms?: number;
  verify?: { focused_window: number };
}

export interface InputResult {
  receipt: ActionReceipt;
  tier: "native" | "desktop";
  route: string;
  detail?: string;
  fallback?: string;
  screenshot?: Picture;
  screenshot_error?: { kind: string; message: string };
  verification_error?: { kind: string; message: string };
}

export type OwnerAccess = Omit<AgentControl, "observed_at" | "age_ms" | "source" | "role"> & {
  role: "owner";
  tasks?: { completed: number; cancelled: number; unconfirmed: number };
};

export interface OwnerReceipt {
  request: number;
  outcome: "current" | "applied" | "pending" | "conflict" | "denied" | "unconfirmed";
  access: OwnerAccess;
}

export interface Administration extends OwnerReceipt {
  manager: boolean;
  roster: Roster;
  participant?: number;
  /** Only returned on successful issuance. Explicit property access only. */
  invitation?: string;
}

export interface ComputerOwner {
  status(): Promise<Administration>;
  setLimits(limits: ControlLimits, revision: number, request?: number): Promise<Administration>;
  inviteAgent(revision: number, request?: number): Promise<Administration>;
  revokeAgent(participant: number, revision: number, request?: number): Promise<Administration>;
  takeOver(revision: number, request?: number): Promise<OwnerReceipt>;
  release(revision: number, request?: number): Promise<OwnerReceipt>;
  /** Requires this owner's active viewing session. Duration 1–900 seconds. */
  share(seconds: number, revision: number, request?: number): Promise<OwnerReceipt>;
  pause(revision: number, request?: number): Promise<OwnerReceipt>;
  resume(revision: number, request?: number): Promise<OwnerReceipt>;
  handOver(revision: number, request?: number): Promise<OwnerReceipt>;
}

export class ComputerClient {
  constructor(options: ComputerOptions);
  computers(): Promise<Computer[]>;
  runSteps(computer: string, steps: readonly Step[], options?: ActionOptions): Promise<ToolReply<InputResult & { completed: number }>>;
  exchange(computer: string, exchange?: Pick<Exchange, "session">): Promise<Exchange>;
  sendMessage(computer: string, text: string, exchange?: Pick<Exchange, "session">): Promise<ToolReply<{ seq: number; receipt: ActionReceipt }>>;
  shareClipboard(computer: string, text: string, exchange?: Pick<Exchange, "session">): Promise<ToolReply<{ seq: number; receipt: ActionReceipt }>>;
  sendFile(computer: string, path: string, name?: string, exchange?: Pick<Exchange, "session">): Promise<SharedFile>;
  receiveFile(computer: string, id: string, path: string, exchange?: Pick<Exchange, "session">): Promise<SharedFile>;
  sshProfile(computer: string, options?: { session?: string; login?: string }): Promise<SshProfile>;
  openSsh(computer: string, options?: { session?: string; login?: string; localPort?: number }): Promise<SshMapping>;
  tools(): Promise<Tool[]>;
  /** Local observations only. Does not open a connection or reset its idle timer. */
  sessionState(computer: string): Promise<SessionState>;
  operators(computer: string): Promise<OperatorView>;
  owner(computer: string, invitation: string): ComputerOwner;
  /** Store one availability category locally without sending a network probe. */
  reportApplication(computer: string, state: Application["state"] | "unknown"): Promise<Application | null>;
  /** Active probe. May open a connection and capture a picture. */
  check(computer: string): Promise<Check>;
  call(computer: string, tool: "computer_operators"): Promise<ToolReply<OperatorView>>;
  call(computer: string, tool: "computer_session_state"): Promise<ToolReply<SessionState>>;
  call(computer: string, tool: "screenshot", args?: Record<string, unknown>): Promise<ToolReply<Picture>>;
  call(computer: string, tool: InputTool, args: ActionOptions): Promise<ToolReply<InputResult>>;
  call(computer: string, tool: "action_result", args: { action_id: string }): Promise<ToolReply<{ receipt: ActionReceipt }>>;
  /** Read a retained receipt without connecting to the remote host. */
  actionResult(computer: string, actionId: string): Promise<ActionReceipt>;
  /** End this client's caller session. */
  close(): Promise<void>;
  /** Never retries a request. Do not replay writes after an uncertain outcome. */
  call<Result = unknown>(computer: string, tool: string, args?: Record<string, unknown>): Promise<ToolReply<Result>>;
}
