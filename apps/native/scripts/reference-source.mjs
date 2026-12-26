// Read the reviewed source revisions without changing the checkout's Git refs.
import { execFileSync } from 'node:child_process';
import path from 'node:path';

// Immutable paired behavior-reference commits (inlined after tools/extcheck removal).
const REFERENCES = Object.freeze({
  current: 'c7f46a05641b23944d3692c9d80f9677c7e1ef1d',
  legacy: '07ed5fa17ee640659cb075f9cad1af2095011d60',
});

export const root = path.resolve(import.meta.dirname, '../../..');
export const legacy = { name: 'v1.2.0', commit: REFERENCES.legacy };
export const main = { name: 'main', commit: REFERENCES.current };
const storage = { name: 'v1.3.0', commit: '3a4edb1f912eb2ab05af821406ac1181d35dee1e' };

export const sourceAt = commit => file => execFileSync('git', ['show', `${commit}:${file}`], {
  cwd: root, encoding: 'utf8', maxBuffer: 8 * 1024 * 1024,
});

export function desktopAt(version) {
  const release = [legacy, storage].find(pin => pin.name === version);
  if (!release) throw Error(`Unknown desktop release ${version}`);
  const read = sourceAt(release.commit);
  return file => read('apps/desktop/src/' + file);
}
