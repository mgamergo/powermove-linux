import type { Commit, SnapshotNode } from "../src/protocol";
import { nativeTools } from "../../native-tools";

/** Development/test utility only. The examples use the real Rust validators. */
export function nativeWire() {
  const [surface, kit, host] = nativeTools(
    "pm-surface",
    "example",
    "surface_wire",
    "ui_kit_wire",
    "host_wire",
  );
  return { surface, kit, host };
}

interface AXNode {
  id: number;
  role: string;
  label: string | null;
  value: string | null;
  help: string | null;
  selected: boolean | null;
  disabled: boolean;
  rowCount: number | null;
  children: number[];
  actions: string[];
  numericValue: number | null;
  toggled: string;
  expanded: boolean | null;
}

interface Inspection {
  accepted: true;
  nodes: Record<number, SnapshotNode>;
  diagnostics: unknown[];
  wireDiagnostics: unknown[];
  focusOrder: number[];
  ax: AXNode[];
  accessibilityNodes: number;
}

export function inspectPanel(
  commits: readonly Commit[],
  display?: { appearance: number; focus?: number },
  executable?: string,
): Inspection[] {
  if (!commits.length) return [];
  const command = executable
    ? [executable]
    : [process.env.PM_UI_KIT_WIRE ?? nativeWire().kit, "--inspect"];
  const result = Bun.spawnSync(command, {
    stdin: Buffer.from(
      commits
        .map((commit) => JSON.stringify({ commit, ...display }))
        .join("\n") + "\n",
    ),
  });
  if (result.exitCode !== 0) throw new Error(result.stderr.toString());
  const rows: Inspection[] = result.stdout
    .toString()
    .trim()
    .split("\n")
    .map((line) => {
      const row = JSON.parse(line);
      if (row?.accepted !== true || !Array.isArray(row.ax))
        throw new Error(`Invalid panel commit: ${line}`);
      return row;
    });
  if (rows.length !== commits.length)
    throw new Error("Incomplete panel replay");
  return rows;
}
