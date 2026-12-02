#!/usr/bin/env node
const fs = require("node:fs");
const fsp = require("node:fs/promises");
const path = require("node:path");
const { spawn } = require("node:child_process");
const readline = require("node:readline");

function usage() {
  console.log(`Usage:
  node tools/rollout-inspector/show-patch.js <session-id|rollout.jsonl[.zst]> --ordinal <n> [options]

Options:
  --codex-home <path>  Root path for session rollouts (default: ~/.codex)
  --help, -h           Show help
`);
}

function parseArgs(argv) {
  const args = { target: null, ordinal: null, codexHome: path.join(require("node:os").homedir(), ".codex") };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--help" || arg === "-h") {
      usage();
      process.exit(0);
    }
    if (arg === "--ordinal") {
      args.ordinal = Number(argv[++i]);
      continue;
    }
    if (arg === "--codex-home") {
      const value = argv[++i];
      if (!value || value.startsWith("--")) throw new Error("missing value for --codex-home");
      args.codexHome = path.resolve(value);
      continue;
    }
    if (arg.startsWith("--")) throw new Error(`unknown option: ${arg}`);
    if (args.target) throw new Error(`unexpected argument: ${arg}`);
    args.target = arg;
  }
  if (!args.target || !Number.isSafeInteger(args.ordinal) || args.ordinal < 0) {
    usage();
    throw new Error("provide a rollout/session and a non-negative --ordinal");
  }
  return args;
}

async function findRolloutFile(sessionId, codexHome) {
  const roots = ["sessions", "archived_sessions", "ephemeral_sessions"].map(
    (segment) => path.join(codexHome, segment),
  );
  const suffixes = [`${sessionId}.jsonl`, `${sessionId}.jsonl.zst`];
  const matches = [];

  async function visit(dirPath) {
    let entries;
    try {
      entries = await fsp.readdir(dirPath, { withFileTypes: true });
    } catch (error) {
      if (error?.code === "ENOENT") return;
      throw error;
    }
    for (const entry of entries) {
      const fullPath = path.join(dirPath, entry.name);
      if (entry.isDirectory()) {
        await visit(fullPath);
      } else if (entry.isFile() && suffixes.some((suffix) => entry.name.endsWith(suffix))) {
        matches.push(fullPath);
      }
    }
  }

  for (const root of roots) await visit(root);
  if (matches.length === 0) throw new Error(`could not find rollout for session ${sessionId} under ${codexHome}`);
  if (matches.length > 1) throw new Error(`found multiple rollouts for session ${sessionId}:\n${matches.join("\n")}`);
  return matches[0];
}

async function resolveRolloutFile(target, codexHome) {
  const explicitPath = path.resolve(target);
  try {
    const stat = await fsp.stat(explicitPath);
    if (stat.isFile() && /\.jsonl(?:\.zst)?$/.test(explicitPath)) return explicitPath;
  } catch (error) {
    if (error?.code !== "ENOENT") throw error;
  }
  return findRolloutFile(path.basename(target).replace(/\.jsonl(?:\.zst)?$/, ""), codexHome);
}

function colorizePatch(patch) {
  if (!process.stdout.isTTY || process.env.NO_COLOR !== undefined) return patch;
  const reset = "\x1b[0m";
  return patch.replace(/^(\+{1}(?!\+).*|-(?!-).*)$/gm, (line) => {
    const color = line.startsWith("+") ? "32" : "31";
    return `\x1b[${color}m${line}${reset}`;
  });
}

function extractPatch(record) {
  const payload = record?.payload ?? {};
  if (payload.type === "custom_tool_call" && payload.name === "apply_patch") {
    return typeof payload.input === "string" ? payload.input : JSON.stringify(payload.input ?? payload.arguments, null, 2);
  }
  if (payload.type === "function_call" && payload.name === "apply_patch") {
    const input = payload.arguments ?? payload.input;
    return typeof input === "string" ? input : JSON.stringify(input, null, 2);
  }
  if (payload.type === "custom_tool_call" && typeof payload.input === "string") {
    const input = payload.input;
    const assignment = /\b(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*=\s*("(?:\\.|[^"\\])*")\s*;[\s\S]*?\btools\.apply_patch\(\s*\1\s*\)/.exec(input);
    if (assignment) return JSON.parse(assignment[2]);
    const direct = /\btools\.apply_patch\(\s*("(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')\s*\)/.exec(input);
    if (direct) {
      if (direct[1].startsWith('"')) return JSON.parse(direct[1]);
      return direct[1].slice(1, -1).replace(/\\'/g, "'").replace(/\\\\/g, "\\");
    }
  }
  return null;
}

async function readRecordAtOrdinal(filePath, ordinal) {
  let input;
  let child = null;
  let stderr = "";
  let childClosed = null;
  if (filePath.endsWith(".zst")) {
    child = spawn("zstd", ["-dcq", "--", filePath], { stdio: ["ignore", "pipe", "pipe"] });
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", (chunk) => { stderr += chunk; });
    childClosed = new Promise((resolve, reject) => {
      child.once("error", reject);
      child.once("close", (code, signal) => resolve({ code, signal }));
    });
    input = child.stdout;
  } else {
    input = fs.createReadStream(filePath, { encoding: "utf8" });
  }

  const lines = readline.createInterface({ input, crlfDelay: Infinity });
  let record = null;
  for await (const line of lines) {
    if (!line) continue;
    let parsed;
    try {
      parsed = JSON.parse(line);
    } catch {
      continue;
    }
    if (parsed?.ordinal === ordinal) {
      record = parsed;
      break;
    }
  }
  lines.close();
  if (record && child && child.exitCode === null) child.kill("SIGTERM");
  if (!child && record) input.destroy();
  if (childClosed) {
    const result = await childClosed;
    if (!record && result.code !== 0) throw new Error(`zstd could not read ${filePath}: ${stderr.trim() || result.signal || result.code}`);
  }
  return record;
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const filePath = await resolveRolloutFile(args.target, args.codexHome);
  const record = await readRecordAtOrdinal(filePath, args.ordinal);
  if (!record) throw new Error(`ordinal ${args.ordinal} not found in ${filePath}`);
  const patch = extractPatch(record);
  if (patch === null) {
    const payload = record.payload ?? {};
    throw new Error(`ordinal ${args.ordinal} is ${record.type}/${payload.type ?? "unknown"} (${payload.name ?? "unnamed"}), not a recognizable apply_patch call`);
  }
  console.error(`${filePath} :: ordinal ${args.ordinal}`);
  const output = patch.endsWith("\n") ? patch : `${patch}\n`;
  process.stdout.write(colorizePatch(output));
}

main().catch((error) => {
  console.error(error instanceof Error ? error.message : String(error));
  process.exit(1);
});
