import { scene3d, sourceAt } from './oracle.mjs';
import { sceneCases, writeCases } from './scene-cases.mjs';

writeCases('scene3d-source-read.json', `3D source ${scene3d}; independent TypeScript`, sceneCases(sourceAt(scene3d)));
