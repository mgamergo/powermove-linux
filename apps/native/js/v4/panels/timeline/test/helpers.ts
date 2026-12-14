import { beforeAll } from "bun:test";
import { nativeTools } from "../../../../native-tools";
import { createRoot, type Commit } from "../../../src";
/** Local synthetic wire recorder; never an application host or model fallback. */
export function recorder() {
  const commits: Commit[] = [];
  const root = createRoot(async (commit) => {
    commits.push(structuredClone(commit));
    return { accepted: true, revision: commit.baseRevision + 1 };
  });
  return { root, commits };
}

export function nativeValidators() {
  const [model, surface] = nativeTools(
    "pm-panel-timeline",
    "example",
    "v4_timeline_wire",
    "v4_timeline_surface_wire",
  );
  return { model, surface };
}

beforeAll(() => {
  nativeValidators();
}, 120_000);
