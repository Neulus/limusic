/**
 * Compiles the sidecar into a standalone executable named for Tauri's
 * `externalBin`: `src-tauri/binaries/limusic-ai-<rust-triple>[.exe]`.
 *
 *   bun run build                                   # host triple from `rustc -vV`
 *   bun run build -- --target x86_64-pc-windows-msvc
 *
 * Uses only Bun/Node APIs so it runs unchanged on macOS, Linux and Windows.
 */
import { mkdirSync, statSync } from "node:fs";
import { join, relative } from "node:path";

const BUN_TARGETS: Record<string, string> = {
  "aarch64-apple-darwin": "bun-darwin-arm64",
  "x86_64-apple-darwin": "bun-darwin-x64",
  "x86_64-unknown-linux-gnu": "bun-linux-x64-baseline",
  "aarch64-unknown-linux-gnu": "bun-linux-arm64",
  "x86_64-pc-windows-msvc": "bun-windows-x64-baseline",
};

function fail(message: string): never {
  console.error(`build: ${message}`);
  process.exit(1);
}

function parseTarget(argv: readonly string[]): string | undefined {
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]!;
    if (arg === "--target") return argv[i + 1] ?? fail("--target needs a Rust target triple");
    if (arg.startsWith("--target=")) return arg.slice("--target=".length);
    if (arg !== "--") fail(`unknown argument: ${arg}`);
  }
  return undefined;
}

function hostTriple(): string {
  const rustc = Bun.spawnSync(["rustc", "-vV"], { stdout: "pipe", stderr: "pipe" });
  if (!rustc.success) fail("`rustc -vV` failed; pass --target <rust-triple>");
  const host = /^host:\s*(\S+)$/m.exec(rustc.stdout.toString())?.[1];
  return host ?? fail("could not find the host triple in `rustc -vV` output");
}

const triple = parseTarget(process.argv.slice(2)) ?? hostTriple();
const bunTarget =
  BUN_TARGETS[triple] ?? fail(`unsupported target ${triple}; supported: ${Object.keys(BUN_TARGETS).join(", ")}`);

const root = join(import.meta.dir, "..");
const binDir = join(root, "..", "src-tauri", "binaries");
const outfile = join(binDir, `limusic-ai-${triple}${triple.includes("windows") ? ".exe" : ""}`);
mkdirSync(binDir, { recursive: true });

// Bedrock's AWS SDK is reached only through pi-ai's bundler-opaque import and we never register
// the provider, so the SDK stays out of the binary without extra flags.
const args = [
  "build",
  "--compile",
  "--minify",
  "--sourcemap=none",
  `--target=${bunTarget}`,
  join(root, "src", "main.ts"),
  "--outfile",
  outfile,
];
console.error(`build: ${triple} (${bunTarget}) -> ${relative(process.cwd(), outfile)}`);
const build = Bun.spawnSync([process.execPath, ...args], { cwd: root, stdout: "inherit", stderr: "inherit" });
if (!build.success) fail(`bun build exited with code ${build.exitCode}`);

const size = statSync(outfile).size;
console.error(`build: wrote ${outfile} (${(size / 1024 / 1024).toFixed(1)} MiB)`);
