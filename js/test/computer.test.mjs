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
      const [{ id }, { id: partner }] = await sdk.computers();
      expect((await sdk.sessionState(id)).state).toBe("idle");
      const shot = await sdk.call(id, "screenshot", { via: "desktop" });
      expect(shot.images[0].mime).toBe("image/jpeg");
      const other = new ComputerClient({ token, port: Number(port) });
      const args = { x: 40, y: 50, capture: shot.result.capture, action_id: "pointer", screenshot: true };
      await expect(other.call(id, "click", args)).rejects.toMatchObject({
        receipt: { status: "stale_capture" },
      });
      const clicked = await sdk.call(id, "click", args);
      expect(clicked.result.receipt.status).toBe("accepted");
      expect(clicked.result.screenshot.fresh).toBe(true);
      await expect(sdk.call(id, "click", args)).rejects.toMatchObject({
        status: 409, receipt: { status: "accepted" },
      });
      expect((await sdk.actionResult(id, "pointer")).status).toBe("accepted");
      expect((await other.actionResult(id, "pointer")).status).toBe("stale_capture");
      const one = await sdk.operators(id);
      expect(one.roster.limits).toEqual({ total: 3, humans: 1, agents: 2 });
      const two = await other.operators(partner);
      expect(two.me).not.toBe(one.me);
      expect(two.roster.operators.map((member) => member.participant)).toContain(one.me);
      expect(two.roster.operators.find((member) => member.participant === one.me)?.position)
        .toMatchObject({ x: 40, y: 50 });
      expect((await other.sessionState(partner)).operators.me).toBe(two.me);
      await other.close();
      expect(clicked.result.tier).toBe("desktop");
      await sdk.reportApplication(id, "timeout");
      const session = await sdk.sessionState(id);
      expect(session.participants[0].source).toBe("agent_desktop");
      expect(session.state).toBe("connected");
      expect(session.recovery.application.state).toBe("timeout");
      expect(session.recovery.desktop_idle_in_ms).toBeGreaterThan(0);
      await sdk.close();
    } finally {
      output.close();
      gateway.stdin.end();
      await stopped;
    }
  },
  30_000,
);
