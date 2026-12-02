const fs = require("node:fs");
const path = require("node:path");
const cli = path.join(__dirname, "..", "dist", "cli.js");
fs.chmodSync(cli, 0o755);