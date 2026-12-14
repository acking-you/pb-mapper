import { expect, test } from "bun:test";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { ComputerClient, renderOperatorOverlay } from "pb-mapper/computer";

const example = process.env.PB_MAPPER_COMPUTER_EXAMPLE;

test.skipIf(!example)(
  "the Node SDK observes and operates the synthetic Rust desktop through the real gateway",
  async () => {
    const token = randomBytes(32).toString("base64url");
    const gateway = spawn(example, ["--gateway", "--owner-pipe"], {
      env: { ...process.env, PB_MAPPER_GATEWAY_TOKEN: token },
      stdio: ["pipe", "pipe", "inherit"],
    });
    const stopped = once(gateway, "exit");
    const output = createInterface({ input: gateway.stdout });
    try {
      const [line] = await Promise.race([
        once(output, "line"),
        stopped.then(() => { throw new Error("Gateway exited before listening"); }),
      ]);
      const [port, ownerKey, managerKey, agentKey] = line.split(" ");
      const sdk = new ComputerClient({ token, port: Number(port), timeoutMs: 10_000 });
      const [{ id }, { id: partner }] = await sdk.computers();
      expect((await sdk.sessionState(id)).state).toBe("idle");
      const shot = await sdk.call(id, "screenshot", { via: "desktop" });
      expect(shot.images[0].mime).toBe("image/jpeg");
      const other = new ComputerClient({ token, port: Number(port) });
      const args = { x: 842, y: 490, capture: shot.result.capture, action_id: "pointer", screenshot: true };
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
        .toMatchObject({ x: 842, y: 490 });
      // The second agent can render the first agent over the captured display.
      const overlay = renderOperatorOverlay(two, shot.result, { showSelf: false });
      expect(overlay).toContain('data-participant="' + one.me + '"');
      expect((await other.sessionState(partner)).operators.me).toBe(two.me);
      await other.close();
      expect(clicked.result.tier).toBe("desktop");
      await sdk.reportApplication(id, "timeout");
      const session = await sdk.sessionState(id);
      expect(session.participants[0].source).toBe("agent_desktop");
      expect(session.state).toBe("connected");
      expect(session.recovery.application.state).toBe("timeout");
      expect(session.recovery.desktop_idle_in_ms).toBeGreaterThan(0);
      // A real desktop fallback performs one script and delivers a file
      // through the SDK without a native filesystem or shell grant.
      const script = await sdk.runSteps(id, [
        { op: "swipe", direction: "up" },
        { op: "tap", x: 0.5, y: 0.25 },
      ], { screenshot: true });
      expect(script.result.completed).toBe(2);
      expect(script.result.receipt.status).toBe("accepted");
      const directory = await mkdtemp(join(tmpdir(), "pb-exchange-"));
      try {
        const source = join(directory, "source.bin");
        const saved = join(directory, "saved.bin");
        const data = randomBytes(1024 * 1024 + 37);
        await writeFile(source, data);
        const exchange = await sdk.exchange(id);
        const file = await sdk.sendFile(id, source, undefined, exchange);
        await sdk.receiveFile(id, file.id, saved, exchange);
        expect((await readFile(saved)).equals(data)).toBe(true);
        await sdk.sendMessage(id, "delivered", exchange);
        await sdk.shareClipboard(id, " 000123 ", exchange);
        const shared = await sdk.exchange(id, exchange);
        expect(shared.messages[0].text).toBe("delivered");
        expect(shared.clipboard.text).toBe(" 000123 ");
      } finally {
        await rm(directory, { recursive: true });
      }
      // Owner administration is separate from every tool in the fleet.
      const ordinary = sdk.owner(id, ownerKey);
      const admin = sdk.owner(id, managerKey);
      const fake = sdk.owner(id, agentKey.replace("pba1.", "pbo1."));
      await expect(fake.status()).rejects.toMatchObject({ status: 403 });
      const current = await ordinary.status();
      expect(current.manager).toBe(false);
      expect((await ordinary.inviteAgent(current.access.revision)).outcome).toBe("denied");
      const limits = { humans: 1, agents: 3, total: 3 };
      expect((await ordinary.setLimits(limits, current.access.revision)).outcome).toBe("denied");
      const configured = await admin.setLimits(limits, current.access.revision);
      expect(configured.roster.limits).toEqual(limits);
      const granted = await admin.inviteAgent(configured.access.revision, 100);
      expect(granted.invitation?.startsWith("pba1.")).toBe(true);
      expect(JSON.stringify(granted).includes("pba1.")).toBe(false);
      expect((await admin.inviteAgent(configured.access.revision, 100)).outcome).toBe("conflict");
      const removed = await admin.revokeAgent(granted.participant, granted.access.revision);
      expect(removed.outcome).toBe("applied");
      expect(removed.roster.operators.length).toBe(2);
      const taken = await ordinary.takeOver(removed.access.revision);
      expect(taken.outcome).toBe("applied");
      expect((await admin.status()).roster.operators[0].kind).toBe("human");
      expect((await ordinary.release(taken.access.revision)).outcome).toBe("applied");
      await sdk.close();
    } finally {
      output.close();
      gateway.stdin.end();
      await stopped;
    }
  },
  30_000,
);
