import fs from 'node:fs';
import { evaluate, legacy, sourceAt } from './oracle.mjs';
import { sceneCases, writeCases } from './scene-cases.mjs';
import { z, zodVersion } from './fixture-deps.mjs';

const read = sourceAt(legacy.commit);
writeCases('scene-v1.2.0.json', 'tagged-source', sceneCases(read));

// Keep the tagged exporter adapter. Only its process and output host are simulated.
const { mcpProjectTool } = evaluate(read('apps/desktop/src/renderer/src/legacy/assistant/mcp-project-tools.ts'), ['mcpProjectTool'], { z });
const project = { id: 'synthetic-project', w: 1920, h: 1080, fps: 30 };
const fixtures = [];
for (const args of [{}, { format: 'prores', range: 'work', alpha: true, audio: false, motionBlur: false, name: 'Synthetic' }, { alpha: true }]) {
  let options = null;
  const host = {
    proj: project, Projects: { put() {} },
    Export: {
      busy: false,
      async run(input) {
        options = input;
        return { path: input.format === 'prores' ? '$exports/synthetic.mov' : '$exports/synthetic.mp4' };
      },
    },
  };
  try {
    const result = await mcpProjectTool(host, '__mcp_export_video', args);
    fixtures.push({ arguments: args, project, result, options });
  } catch (error) {
    fixtures.push({ arguments: args, error: error.message });
  }
}
const evidence = `tagged-source; zod ${zodVersion}; synthetic exporter host`;
fs.writeFileSync(new URL('../fixtures/export-v1.2.0.json', import.meta.url), JSON.stringify({ evidence, fixtures }, null, 2) + '\n');
