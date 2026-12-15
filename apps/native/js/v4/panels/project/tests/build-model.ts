import { nativeTools } from "../../../../native-tools";

export function binaries() {
  const { PM_PROJECT_MODEL_HOST, PM_PROJECT_INSPECT_WIRE } = process.env;
  if (PM_PROJECT_MODEL_HOST && PM_PROJECT_INSPECT_WIRE) {
    return { model: PM_PROJECT_MODEL_HOST, inspect: PM_PROJECT_INSPECT_WIRE };
  }
  const [model, inspect] = nativeTools(
    "pm-project-panel-check",
    "bin",
    "project-model-host",
    "project-inspect-wire",
  );
  return { model, inspect };
}
if (import.meta.main) console.log(binaries());
