#!/usr/bin/env node

const { spawn } = require("node:child_process");
const path = require("node:path");

const executableName = process.platform === "win32" ? "catdesk.exe" : "catdesk";
const binaryPath = path.join(__dirname, "bin", executableName);

const child = spawn(binaryPath, process.argv.slice(2), {
  cwd: process.cwd(),
  env: process.env,
  stdio: "inherit",
});

const signalHandlers = new Map();
if (process.platform !== "win32" && process.argv[2] === "--headless") {
  for (const signal of ["SIGINT", "SIGTERM"]) {
    const handler = () => {
      if (child.exitCode === null && child.signalCode === null) {
        child.kill(signal);
      }
    };
    signalHandlers.set(signal, handler);
    process.on(signal, handler);
  }
}

child.on("error", (error) => {
  console.error(`CatDesk failed to start: ${error.message}`);
  console.error("Reinstall CatDesk after the matching GitHub Release binary is available.");
  process.exit(1);
});

child.on("exit", (code, signal) => {
  for (const [name, handler] of signalHandlers) {
    process.removeListener(name, handler);
  }
  if (signal) {
    process.kill(process.pid, signal);
    return;
  }
  process.exit(code ?? 1);
});
