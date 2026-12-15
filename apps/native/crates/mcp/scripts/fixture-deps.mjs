// Optional generators share the workspace's pinned dependencies.
import { createRequire } from 'node:module';
import path from 'node:path';
import { root } from './oracle.mjs';

export const fromRegistry = createRequire(path.join(root, 'packages/registry/package.json'));
const prefix = process.env.PM_ORACLE_MODULE_ROOT;
const load = prefix ? createRequire(path.resolve(prefix, 'package.json')) : fromRegistry;
export const zodVersion = load('zod/package.json').version;
if (zodVersion !== '4.6.5') throw Error('Tagged Zod 4.6.5 required');
export const { z } = load('zod');
