import { expect, test } from "bun:test";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { createInterface } from "node:readline";
import { ComputerClient } from "pb-mapper/computer";

const example = process.env.PB_MAPPER_COMPUTER_EXAMPLE;

test.skipIf(!example)(
  "the Node SDK observes and operates the synthetic Rust desktop through the real gateway",
  async () => {
    const token = randomBytes(32).toString("base64url");
    const gateway = spawn(example, ["--gateway"], {
      env: { ...process.env, PB_MAPPER_GATEWAY_TOKEN: token },
      stdio: ["pipe", "pipe", "inherit"],
    });
    const stopped = once(gateway, "exit");
    const output = createInterface({ input: gateway.stdout });
    try {
      const [port] = await Promise.race([
        once(output, "line"),
        stopped.then(() => { throw new Error("Gateway exited before listening"); }),
      ]);
      const sdk = new ComputerClient({ token, port: Number(port), timeoutMs: 10_000 });
      const [{ id }] = await sdk.computers();
      expect((await sdk.sessionState(id)).state).toBe("idle");
      const shot = await sdk.call(id, "screenshot", { via: "desktop" });
      expect(shot.images[0].mime).toBe("image/jpeg");
      const clicked = await sdk.call(id, "click", {
        x: 40, y: 50, capture: shot.result.capture,
      });
      expect(clicked.result.tier).toBe("desktop");
      expect((await sdk.sessionState(id)).participants[0].source).toBe("agent_desktop");
    } finally {
      output.close();
      gateway.stdin.end();
      await stopped;
    }
  },
  30_000,
);
