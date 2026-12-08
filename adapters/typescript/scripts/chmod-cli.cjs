const fs = require("node:fs");
const path = require("node:path");
for (const name of ["cli.js", "bin.js"]) {
  const target = path.join(__dirname, "..", "dist", name);
  if (fs.existsSync(target)) {
    fs.chmodSync(target, 0o755);
  }
}
