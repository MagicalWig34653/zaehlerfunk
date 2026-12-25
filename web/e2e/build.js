// Compiles the preview server once, so the tests do not wait for each other's build.
const { execFileSync } = require("child_process");

module.exports = () => execFileSync("cargo", ["test", "--locked", "--lib", "--no-run"], { cwd: `${__dirname}/../../core`, stdio: "inherit" });
