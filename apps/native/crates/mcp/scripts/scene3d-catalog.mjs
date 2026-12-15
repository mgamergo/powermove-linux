// Regenerate only the owner-selected 3D contract. No app or extension code runs.
import { evaluate, scene3d, sourceAt, verifyFixture } from './oracle.mjs';

const spec = sourceAt(scene3d)('apps/desktop/src/main/agent-tools/spec.ts');
const { POWERMOVE_AGENT_TOOLS } = evaluate(spec, ['POWERMOVE_AGENT_TOOLS'], {
  COMMAND_JSON_LIMIT: 2000000, EXTENSION_ID: /^[a-z][a-z0-9.-]+$/,
  ORCHESTRATION_TOOL_NAMES: [], ORCHESTRATION_TOOLS: [],
});
const tools = POWERMOVE_AGENT_TOOLS.filter(tool => ['get_3d_scene', 'edit_3d'].includes(tool.name));
verifyFixture('scene3d-source-catalog', { source: scene3d, tools });
