import { readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';

const webSource = process.argv[2];
if (!webSource) throw new Error('Pass the patched web source directory.');

const catalog = JSON.parse(await readFile(new URL('./studio-templates.json', import.meta.url), 'utf8'));
const index = catalog.map(({ id, title, category, description, layout }) => ({
  id, title, category, description, layout,
}));
await writeFile(join(webSource, 'src/components/app/view-actions/studio-template-index.json'), JSON.stringify(index));
