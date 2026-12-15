import { main } from './oracle.mjs';
import { catalog } from './main-oracle.mjs';
import { checkErrors } from './gate-cases.mjs';

await checkErrors(main, catalog, 'invented_tool');
