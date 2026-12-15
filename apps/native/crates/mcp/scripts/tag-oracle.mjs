import { legacy, loadCatalog, sourceAt } from './oracle.mjs';
export { root, evaluate } from './oracle.mjs';
export const tag = sourceAt(legacy.commit);
export const catalog = loadCatalog(legacy, import.meta.url);
