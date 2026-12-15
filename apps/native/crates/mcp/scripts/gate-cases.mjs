// Run both generations of the external session and bridge against the same access matrix.
import { evaluate, fixtureKey, sourceAt, verifyFixture } from './oracle.mjs';
import { fromRegistry, z, zodVersion } from './fixture-deps.mjs';

const ts = fromRegistry('typescript');
// The session constructor uses parameter properties, which strip-only Node cannot execute.
function compileSession(source) {
  return ts.transpileModule(source, {
    compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.None },
  }).outputText;
}

function refusalCases(catalog, unknown) {
  const cases = [];
  const add = (state, tool, args = {}) => cases.push({ state, tool, args });
  const special = new Set(['start_session', 'finish_session', 'list_projects', 'create_project', 'open_project']);
  for (const { name } of catalog.tools) {
    add('closed', name);
    if (special.has(name)) continue;
    add('none', name);
    if (!catalog.inspection.includes(name)) add('editor', name);
    if (!catalog.app.includes(name)) add('app', name);
  }
  for (const state of ['none', 'project', 'editor', 'app']) add(state, unknown, { operation: 'read' });
  for (const tool of ['start_session', 'create_project', 'open_project']) add('project', tool);
  for (const state of ['none', 'project']) {
    for (const args of [{}, { commit: 1 }, { commit: true, extra: 1, another: 2 }]) add(state, 'finish_session', args);
  }
  add('none', 'finish_session', { commit: true });
  for (const args of [
    {}, { prompt: 1, access: 'x', context: null, x: 1 }, { prompt: '', access: 1 },
    { prompt: 'x', extra: 1 }, { prompt: 'x', access: null }, { prompt: 'x', access: 'editor', context: 'app' },
  ]) add('none', 'start_session', args);
  cases.push({ state: 'none', tool: 'start_session', args: {}, recipe: 'oversized-prompt' });
  return cases;
}

export async function checkErrors(pin, catalog, unknown) {
  const read = sourceAt(pin.commit);
  const bridge = read('apps/desktop/src/main/agent-tools/bridge.ts');
  const method = bridge.slice(bridge.indexOf('  async callTool('), bridge.indexOf('  private async runOutsideSandbox'));
  const { callTool } = evaluate(method.replace('  async callTool(', 'async function callTool('), ['callTool'], {
    OUTSIDE_SANDBOX_TOOL_NAME: 'run_outside_sandbox',
    POWERMOVE_AGENT_TOOLS: catalog.tools.slice(7),
    POWERMOVE_LIVE_INSPECTION_TOOL_NAMES: catalog.inspection,
    POWERMOVE_APP_AGENT_TOOLS: catalog.tools.filter(tool => catalog.app.includes(tool.name)),
  });
  const external = read('apps/desktop/src/main/agent-tools/external-session.ts');
  const { ExternalAgentSession } = evaluate(external, ['ExternalAgentSession'], { z }, compileSession);
  const cases = refusalCases(catalog, unknown);
  for (const test of cases) {
    const instance = new ExternalAgentSession({ bridge: { callTool: (...args) => callTool.call({}, ...args) } });
    if (test.state === 'closed') instance.disconnected = true;
    else if (test.state !== 'none') instance.session = {
      inspectionOnly: test.state === 'editor', context: test.state === 'app' ? 'app' : 'project',
      isClosed: () => false, isFinishing: () => false, owner: { isDestroyed: () => false },
    };
    const args = test.recipe === 'oversized-prompt' ? { prompt: '😀'.repeat(200001) } : test.args;
    try {
      await instance.call(test.tool, args);
    } catch (error) {
      if (['TypeError', 'ReferenceError'].includes(error.name)) throw error;
      test.error = error.message;
      continue;
    }
    throw Error('Oracle case reached a body instead of a refusal');
  }
  verifyFixture('error-precedence-' + fixtureKey(pin), { tag: pin.name, commit: pin.commit, zod: zodVersion, cases });
  process.stdout.write(`${cases.length} tagged gate/parser refusals\n`);
}
