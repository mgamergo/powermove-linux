// Keep simple source probes independent of the full catalog and npm packages.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import { stripTypeScriptTypes } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import vm from 'node:vm';

export const root = path.resolve(import.meta.dirname, '../../../../..');
export const sourceAt = commit => file => execFileSync('git', ['show', `${commit}:${file}`], {
  cwd: root, encoding: 'utf8', maxBuffer: 8 * 1024 * 1024,
});
export const legacy = { name: 'v1.2.0', commit: '07ed5fa17ee640659cb075f9cad1af2095011d60' };
export const main = { name: 'main', commit: 'c7f46a05641b23944d3692c9d80f9677c7e1ef1d' };
export const tag = sourceAt(main.commit);
export const scene3d = 'b81b94c66';

export function evaluate(source, names, bindings = {}, compile = stripTypeScriptTypes) {
  const code = compile(source.replace(/^import .*;\n/gm, '').replace(/^export /gm, ''));
  return vm.runInNewContext(`${code}\n;({${names.join(',')}})`, bindings);
}

export function verifyFixture(name, data) {
  const target = new URL(`../fixtures/${name}.json`, import.meta.url);
  if (process.argv.includes('--write')) fs.writeFileSync(target, JSON.stringify(data, null, 2) + '\n');
  else if (JSON.stringify(JSON.parse(fs.readFileSync(target))) !== JSON.stringify(data)) {
    throw Error(`Frozen ${name} fixture drift`);
  }
}

export const fixtureKey = pin => pin === main ? 'main-' + main.commit.slice(0, 9) : pin.name;

export function loadCatalog(pin, entry) {
  const read = sourceAt(pin.commit);
  const base = 'apps/desktop/src/main/agent-tools/';
  const shared = evaluate(
    read('apps/desktop/src/shared/agent-orchestration.ts').split('export const AGENT_ORCHESTRATION_INSTRUCTIONS')[0],
    ['ORCHESTRATION_TOOL_NAMES'],
  );
  const orch = evaluate(read(base + 'orchestration-spec.ts'), ['ORCHESTRATION_TOOLS'], shared);
  const manifest = read('packages/registry/src/manifest.ts');
  const limit = read('apps/desktop/src/shared/edit-limits.ts').match(/= ([\d_]+)/)[1];
  const agent = evaluate(read(base + 'spec.ts'), [
    'POWERMOVE_AGENT_TOOLS', 'POWERMOVE_LIVE_INSPECTION_TOOL_NAMES', 'POWERMOVE_APP_AGENT_TOOLS',
  ], {
    ...shared, ...orch,
    EXTENSION_ID: vm.runInNewContext(manifest.match(/export const EXTENSION_ID = (.*);/)[1]),
    COMMAND_JSON_LIMIT: Number(limit.replaceAll('_', '')),
  });
  const external = evaluate(read(base + 'external-spec.ts'), ['EXTERNAL_MCP_TOOLS', 'EXTERNAL_MCP_INSTRUCTIONS']);
  const harness = read('apps/desktop/src/renderer/src/legacy/assistant/harness.ts');
  const easing = read('apps/desktop/src/renderer/src/legacy/core/easing.ts');
  const catalog = JSON.parse(JSON.stringify({
    easePresets: evaluate(easing.slice(easing.indexOf('const PRESETS:'), easing.indexOf('const Ease:')), ['PRESETS']).PRESETS,
    commandFields: evaluate(harness.slice(harness.indexOf('const FIELDS:'), harness.indexOf('const clone =')), ['FIELDS']).FIELDS,
    tools: [...external.EXTERNAL_MCP_TOOLS, ...agent.POWERMOVE_AGENT_TOOLS],
    inspection: agent.POWERMOVE_LIVE_INSPECTION_TOOL_NAMES,
    app: agent.POWERMOVE_APP_AGENT_TOOLS.map(tool => tool.name),
    instructions: external.EXTERNAL_MCP_INSTRUCTIONS,
  }));
  if (process.argv[1] === fileURLToPath(entry)) {
    verifyFixture('catalog-' + fixtureKey(pin), catalog);
    const label = pin === main ? 'pinned main ' + pin.commit.slice(0, 9) : pin.name;
    if (!process.argv.includes('--write')) {
      process.stdout.write(`${catalog.tools.length} tool names, descriptions and input schemas identical to ${label}\n`);
    }
  }
  return catalog;
}
