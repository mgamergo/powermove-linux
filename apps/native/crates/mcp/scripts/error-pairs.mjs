import { legacy } from './oracle.mjs';
import { catalog } from './tag-oracle.mjs';
import { checkErrors } from './gate-cases.mjs';

await checkErrors(legacy, catalog, 'project_memory');
