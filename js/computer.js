"use strict";

// This entry point works without loading the native tunnel addon. The gateway
// owns transport, TLS pinning, permissions and the lifetime of each driver.
const http = require("node:http");
const { randomInt, randomUUID } = require("node:crypto");

const writes = new Set([
  "click", "drag", "move_pointer", "scroll", "press_keys", "type_text",
  "ui_action", "focus_window", "launch", "run_command", "start_job", "write_file",
]);

class ComputerError extends Error {
  constructor(kind, message, status = 0) {
    super(message);
    this.name = "ComputerError";
    this.kind = kind;
    this.status = status;
  }
}

function segment(value) {
  if (typeof value !== "string" || !value || value === "." || value === "..") {
    throw new TypeError("Expected a computer id, name or tool name");
  }
  return encodeURIComponent(value);
}

class ComputerClient {
  #token;
  #port;
  #timeout;
  #session;
  #opening;

  constructor({ token, port = 47391, timeoutMs = 90_000 }) {
    if (typeof token !== "string" || !/^[\x21-\x7e]{16,}$/.test(token)) {
      throw new TypeError("Provide a gateway token with at least 16 visible ASCII characters");
    }
    if (!Number.isInteger(port) || port < 1 || port > 65535) {
      throw new RangeError("Invalid gateway port");
    }
    if (!Number.isInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 2147483647) {
      throw new RangeError("Invalid gateway timeout");
    }
    this.#token = token;
    this.#port = port;
    this.#timeout = timeoutMs;
  }

  async computers() {
    return (await this.#request("/computers")).computers;
  }

  async tools() {
    return (await this.#request("/tools")).tools;
  }

  async sessionState(computer) {
    return this.#request("/computers/" + segment(computer) + "/session-state");
  }

  /** Ask the host for a live roster. sessionState() reads only cached observations. */
  async operators(computer) {
    return (await this.call(computer, "computer_operators")).result;
  }

  /** Holds the owner credential locally. No command is exposed to the agent tools. */
  owner(computer, invitation) {
    if (typeof invitation !== "string" || !/^pbo1\.[A-Za-z0-9_-]+$/.test(invitation)) {
      throw new TypeError("Provide a paired owner invitation");
    }
    const path = "/computers/" + segment(computer) + "/owner";
    const send = async (kind, action, expected, request = randomInt(1, 2 ** 46)) => {
      if (!Number.isSafeInteger(expected) || expected < 0 ||
          !Number.isSafeInteger(request) || request < 0 || (action !== "status" && !request)) {
        throw new RangeError("Provide an observed revision and a valid request number");
      }
      const command = { [kind]: { action, expected, request } };
      const { result } = await this.#request(path, { invitation, command });
      if (result?.request !== request) throw new ComputerError("invalid_response", "Missing owner receipt");
      // Copy this secret explicitly. Exclude it from ordinary console and JSON output.
      if (typeof result.invitation === "string") {
        Object.defineProperty(result, "invitation", { enumerable: false });
      }
      return result;
    };
    return Object.freeze({
      status: () => send("admin", "status", 0, 0),
      setLimits: (limits, revision, request) =>
        send("admin", { set_limits: { limits } }, revision, request),
      inviteAgent: (revision, request) => send("admin", "invite_agent", revision, request),
      revokeAgent: (participant, revision, request) =>
        send("admin", { revoke_agent: { participant } }, revision, request),
      takeOver: (revision, request) => send("control", "take_over", revision, request),
      release: (revision, request) => send("control", "release", revision, request),
      share: (seconds, revision, request) => send("control", { share: { seconds } }, revision, request),
      pause: (revision, request) => send("control", "pause", revision, request),
      resume: (revision, request) => send("control", "resume", revision, request),
      handOver: (revision, request) => send("control", "hand_over", revision, request),
    });
  }

  async reportApplication(computer, state) {
    const reply = await this.call(computer, "report_application", { state });
    return reply.result.application;
  }

  async check(computer) {
    return this.#request("/computers/" + segment(computer) + "/check", {});
  }

  async call(computer, tool, args = {}) {
    if (!args || typeof args !== "object" || Array.isArray(args)) {
      throw new TypeError("Tool arguments must be an object");
    }
    const path = "/computers/" + segment(computer) + "/tools/" + segment(tool);
    if (tool === "computer_session_state") return this.#request(path, args);
    const write = writes.has(tool) || (tool === "job" && args.action === "kill");
    if (write && args.action_id === undefined) args = { ...args, action_id: randomUUID() };
    await this.#open();
    try {
      return await this.#request(path, args);
    } catch (error) {
      if (write && error instanceof ComputerError) error.actionId = args.action_id;
      throw error;
    }
  }

  /** Query only in this instance's existing session. Never replay a write. */
  async actionResult(computer, actionId) {
    if (!this.#session) throw new ComputerError("no_session", "No retained session");
    const path = "/computers/" + segment(computer) + "/actions/" + segment(actionId);
    return (await this.#request(path)).result.receipt;
  }

  async #open() {
    if (this.#session) return;
    this.#opening ??= this.#request("/sessions", {}).finally(() => {
      this.#opening = undefined;
    });
    await this.#opening;
  }

  /** Discard this local caller identity. Other agents keep their sessions. */
  async close() {
    await this.#opening;
    if (!this.#session) return;
    try {
      await this.#request("/sessions", undefined, "DELETE");
    } finally {
      this.#session = undefined;
    }
  }

  // No configurable origin, redirect following or request retries. A lost
  // response to a write leaves its outcome unknown.
  #request(path, args, method = args === undefined ? "GET" : "POST") {
    const body = args === undefined ? undefined : Buffer.from(JSON.stringify(args));
    if (body && body.length > 16 << 20) {
      throw new RangeError("Gateway request exceeds 16 MiB");
    }
    const headers = { authorization: "Bearer " + this.#token };
    const session = this.#session;
    if (session) headers["pb-mapper-session-id"] = session;
    if (body) {
      headers["content-type"] = "application/json";
      headers["content-length"] = body.length;
    }
    return new Promise((resolve, reject) => {
      const request = http.request({
        hostname: "127.0.0.1",
        port: this.#port,
        agent: false,
        path: "/v1" + path,
        method,
        headers,
      });
      const deadline = setTimeout(() => {
        reject(new ComputerError("timeout", "Gateway response timed out"));
        request.destroy();
      }, this.#timeout);
      const failed = () => reject(new ComputerError("transport", "Gateway connection failed"));
      request.once("close", () => clearTimeout(deadline));
      request.once("error", failed);
      request.once("response", async (response) => {
        try {
          let length = 0;
          const parts = [];
          for await (const chunk of response) {
            length += chunk.length;
            if (length > 32 << 20) {
              throw new ComputerError("too_large", "Gateway response exceeds 32 MiB");
            }
            parts.push(chunk);
          }
          if (method === "DELETE" && response.statusCode === 204) {
            resolve();
            return;
          }
          const payload = JSON.parse(Buffer.concat(parts, length).toString("utf8"));
          if (response.statusCode !== 200 || payload?.ok !== true) {
            const error = new ComputerError(
              payload?.error?.kind ?? "invalid_response",
              payload?.error?.message ?? "Gateway rejected the request",
              response.statusCode,
            );
            if (error.kind === "no_session" && this.#session === session) this.#session = undefined;
            if (payload?.receipt) error.receipt = payload.receipt;
            throw error;
          }
          if (path === "/sessions" && method === "POST") {
            const id = response.headers["pb-mapper-session-id"];
            if (typeof id !== "string" || !/^[A-Za-z0-9_-]{22}$/.test(id)) {
              throw new ComputerError("invalid_response", "Missing gateway session ID");
            }
            this.#session = id;
          }
          resolve(payload);
        } catch (error) {
          reject(error instanceof ComputerError ? error :
            new ComputerError("invalid_response", "Incomplete or invalid gateway response", response.statusCode));
        } finally {
          clearTimeout(deadline);
        }
      });
      request.end(body);
    });
  }
}

exports.ComputerClient = ComputerClient;
exports.ComputerError = ComputerError;
exports.renderOperatorOverlay = require("./computer-overlay.js").renderOperatorOverlay;
