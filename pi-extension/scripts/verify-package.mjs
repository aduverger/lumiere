import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";

const pkg = JSON.parse(readFileSync(new URL("../package.json", import.meta.url), "utf8"));
const expected = {
  name: "@aduverger/pi-lumiere",
  repositoryUrl: "git+https://github.com/aduverger/lumiere.git",
  repositoryDirectory: "pi-extension",
  homepage: "https://github.com/aduverger/lumiere/tree/main/pi-extension#readme",
  bugs: "https://github.com/aduverger/lumiere/issues",
  author: "Alexandre Duverger",
  license: "MIT",
};

const actual = {
  name: pkg.name,
  repositoryUrl: pkg.repository?.url,
  repositoryDirectory: pkg.repository?.directory,
  homepage: pkg.homepage,
  bugs: pkg.bugs?.url,
  author: pkg.author,
  license: pkg.license,
};

for (const [field, value] of Object.entries(expected)) {
  if (actual[field] !== value) {
    throw new Error(`package ${field} must be ${value} (got ${actual[field]})`);
  }
}

if (pkg.private) throw new Error("package must not be marked private");
if (pkg.publishConfig?.access !== "public") {
  throw new Error("package must publish with public access");
}
if (!pkg.pi?.extensions?.includes("./dist/index.js")) {
  throw new Error("Pi extension manifest missing ./dist/index.js");
}
if (JSON.stringify(pkg.exports) !== JSON.stringify({ ".": "./dist/index.js" })) {
  throw new Error("package must expose only the Pi extension entry point");
}
if (pkg.main !== "./dist/index.js" || pkg.types !== "./dist/index.d.ts") {
  throw new Error("package entry points must use the compiled extension");
}

for (const name of ["@earendil-works/pi-coding-agent", "@earendil-works/pi-tui", "typebox"]) {
  if (pkg.dependencies?.[name]) {
    throw new Error(`${name} must remain a peer dependency`);
  }
  if (pkg.peerDependencies?.[name] !== "*") {
    throw new Error(`${name} must use Pi's bundled runtime`);
  }
}

const rootLicenseUrl = new URL("../../LICENSE", import.meta.url);
if (existsSync(rootLicenseUrl)) {
  const localLicense = readFileSync(new URL("../LICENSE", import.meta.url), "utf8");
  const rootLicense = readFileSync(rootLicenseUrl, "utf8");
  if (localLicense !== rootLicense) {
    throw new Error("pi-extension/LICENSE must match repository root LICENSE");
  }
}

const builtIndex = readFileSync(new URL("../dist/index.js", import.meta.url), "utf8");
if (!builtIndex.includes("./review-display.js")) {
  throw new Error("dist/index.js must import compiled ./review-display.js");
}

const packEnvironment = {
  ...process.env,
  npm_config_cache: new URL("../.npm-cache", import.meta.url).pathname,
};
const packResult = JSON.parse(
  execFileSync("npm", ["pack", "--dry-run", "--json", "--ignore-scripts"], {
    encoding: "utf8",
    env: packEnvironment,
  }),
)[0];

const packed = new Set(packResult.files.map((file) => file.path));
const modules = ["index", "review-display"];
const allowed = new Set([
  "LICENSE",
  "README.md",
  "package.json",
  ...modules.flatMap((module) => [
    `dist/${module}.d.ts`,
    `dist/${module}.d.ts.map`,
    `dist/${module}.js`,
    `dist/${module}.js.map`,
  ]),
]);

for (const file of packed) {
  if (!allowed.has(file)) {
    throw new Error(`package contains unapproved file: ${file}`);
  }
}
for (const file of allowed) {
  if (!packed.has(file)) {
    throw new Error(`package omits required file: ${file}`);
  }
}
for (const file of packed) {
  if (/(^|\/)scripts\/|\.test\.|package-lock\.json|tsconfig/.test(file)) {
    throw new Error(`package contains forbidden development file: ${file}`);
  }
}

console.log("package verification passed");
