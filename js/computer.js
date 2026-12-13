"use strict";

// This entry point works without loading the native tunnel addon. The gateway
// owns transport, TLS pinning, permissions and the lifetime of each driver.
const http = require("node:http");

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

  async check(computer) {
    return this.#request("/computers/" + segment(computer) + "/check", {});
  }

  async call(computer, tool, args = {}) {
    if (!args || typeof args !== "object" || Array.isArray(args)) {
      throw new TypeError("Tool arguments must be an object");
    }
    return this.#request("/computers/" + segment(computer) + "/tools/" + segment(tool), args);
  }

  // No configurable origin, redirect following or request retries. A lost
  // response to a write leaves its outcome unknown.
  #request(path, args) {
    const body = args === undefined ? undefined : Buffer.from(JSON.stringify(args));
    if (body && body.length > 16 << 20) {
      throw new RangeError("Gateway request exceeds 16 MiB");
    }
    const headers = { authorization: "Bearer " + this.#token };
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
        method: body ? "POST" : "GET",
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
          const payload = JSON.parse(Buffer.concat(parts, length).toString("utf8"));
          if (response.statusCode !== 200 || payload?.ok !== true) {
            throw new ComputerError(
              payload?.error?.kind ?? "invalid_response",
              payload?.error?.message ?? "Gateway rejected the request",
              response.statusCode,
            );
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
