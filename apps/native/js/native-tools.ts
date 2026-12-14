/** Build test tools during setup, outside Bun's per-interaction timeout. */
import { join, resolve } from "node:path";

const workspace = resolve(import.meta.dir, "..");
const target = resolve(
  process.env.CARGO_TARGET_DIR ?? join(workspace, "target"),
);
const built = new Set<string>();

export function nativeTools(
  packageName: string,
  kind: "example" | "bin",
  ...names: string[]
) {
  const args = [
    "-p",
    packageName,
    ...names.flatMap((name) => ["--" + kind, name]),
  ];
  const key = args.join(" ");
  if (!built.has(key)) {
    const result = Bun.spawnSync([
      "cargo",
      "build",
      "--locked",
      "--manifest-path",
      join(workspace, "Cargo.toml"),
      "--target-dir",
      target,
      ...args,
    ]);
    if (result.exitCode !== 0) throw new Error(result.stderr.toString());
    built.add(key);
  }
  const dir = join(target, "debug", kind === "example" ? "examples" : "");
  const suffix = process.platform === "win32" ? ".exe" : "";
  return names.map((name) => join(dir, name + suffix));
}
