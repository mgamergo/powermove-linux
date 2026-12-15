import { nativeTools } from "../../../../native-tools";
import { resolve } from "node:path";

export const inspectorWire = process.env.PM_INSPECTOR_WIRE_TARGET
  ? resolve(
      process.env.PM_INSPECTOR_WIRE_TARGET,
      "debug/examples/inspector_wire",
    )
  : nativeTools("pm-panel-inspector", "example", "inspector_wire")[0];
