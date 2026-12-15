import { loadCatalog, main } from './oracle.mjs';
export { root, tag, evaluate } from './oracle.mjs';
export const reference = main.commit;
export const catalog = loadCatalog(main, import.meta.url);
