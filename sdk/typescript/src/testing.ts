/**
 * A private `dibsd` for your own tests (`import { DibsTestServer } from "dibs-lock/testing"`).
 *
 *   const server = await DibsTestServer.start();            // a free port, in memory (--dev)
 *   const dibs = await server.connect({ id: "alice", kind: "human" });
 *   ...
 *   await server.stop();
 *
 * The binary is found in this order: `exe` in the options, `$DIBSD`, `target/debug/dibsd` of the Dibs repository
 * above this file, `dibsd` on the PATH. Extra flags go in `args`. `stop()` then `start()` again simulates a restart
 * on the same port (state is lost, as without `--data`).
 */
import { ChildProcess, spawn } from "child_process";
import { existsSync } from "fs";
import * as net from "net";
import * as path from "path";
import { Actor, Client, ClientOptions, connect } from "./index";

export interface TestServerOptions {
  /** Path to `dibsd`. */
  exe?: string;
  /** Extra `dibsd` flags, for example `["--auth-file", file]`. */
  args?: string[];
  /** A fixed port; default a free one. */
  port?: number;
}

export function findDibsd(exe?: string): string {
  if (exe) return exe;
  if (process.env.DIBSD) return process.env.DIBSD;
  const name = process.platform === "win32" ? "dibsd.exe" : "dibsd";
  for (let dir = __dirname, prev = ""; dir !== prev; prev = dir, dir = path.dirname(dir)) {
    const c = path.join(dir, "target", "debug", name);
    if (existsSync(path.join(dir, "Cargo.toml")) && existsSync(c)) return c;
  }
  return "dibsd";   // the PATH; spawn reports it if it is not there
}

function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const s = net.createServer();
    s.once("error", reject);
    s.listen(0, "127.0.0.1", () => { const p = (s.address() as net.AddressInfo).port; s.close(() => resolve(p)); });
  });
}

function reachable(port: number): Promise<boolean> {
  return new Promise((resolve) => {
    const s = net.connect(port, "127.0.0.1");
    s.once("connect", () => { s.destroy(); resolve(true); });
    s.once("error", () => resolve(false));
  });
}

export class DibsTestServer {
  private proc?: ChildProcess;
  private clients: Client[] = [];
  private constructor(readonly port: number, private readonly exe: string, private readonly args: string[]) {}

  get endpoint(): string { return `127.0.0.1:${this.port}`; }

  static async start(o: TestServerOptions = {}): Promise<DibsTestServer> {
    const s = new DibsTestServer(o.port ?? await freePort(), findDibsd(o.exe), o.args ?? []);
    await s.restart();
    return s;
  }

  /** Start the process again after `stop()` (a no-op while it runs). */
  async restart(timeoutMs = 10000): Promise<void> {
    if (this.proc && this.proc.exitCode === null && !this.proc.killed) return;
    const proc = spawn(this.exe, ["--dev", "--listen", this.endpoint, "--tick-ms", "50", ...this.args], { stdio: "ignore" });
    this.proc = proc;
    let failed: Error | undefined;
    proc.once("error", (e) => { failed = new Error(`cannot run ${this.exe}: ${e.message} (set $DIBSD or run \`cargo build -p dibsd\`)`); });
    proc.once("exit", (code) => { failed = new Error(`dibsd exited with code ${code}; check the flags ${JSON.stringify(this.args)}`); });
    const end = Date.now() + timeoutMs;
    while (Date.now() < end) {
      if (failed) throw failed;
      if (await reachable(this.port)) return;
      await new Promise((r) => setTimeout(r, 30));
    }
    await this.stop();
    throw new Error("dibsd did not start");
  }

  /** A client of this server; `stop()` closes it. */
  async connect(actor?: Actor, opts: ClientOptions = {}): Promise<Client> {
    const c = await connect({ ...opts, endpoints: [this.endpoint], actor: actor ?? opts.actor });
    this.clients.push(c);
    return c;
  }

  async stop(): Promise<void> {
    for (const c of this.clients.splice(0)) c.close();
    const p = this.proc;
    this.proc = undefined;
    if (p && p.exitCode === null) {
      await new Promise<void>((resolve) => { p.once("exit", () => resolve()); p.kill(); });
    }
  }
}
