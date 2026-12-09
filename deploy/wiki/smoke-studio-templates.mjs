import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { setTimeout as wait } from 'node:timers/promises';
import { withSignedInBrowser } from './smoke-browser.mjs';

const elementKey = 'element-6066-11e4-a52e-4f735466cecf';

async function eventually(read, message) {
  for (let attempt = 0; attempt < 80; attempt += 1) {
    const result = await read();
    if (result) return result;
    await wait(250);
  }
  assert.fail(message);
}

export async function verifyStudioTemplatesInBrowser({ parentId, read, ...browser }) {
  const catalog = JSON.parse(await readFile(new URL('./studio-templates.json', import.meta.url), 'utf8'));
  assert.equal(catalog.length, 30);
  assert.equal(new Set(catalog.map((template) => template.id)).size, 30);
  const root = `/api/workspace/${browser.workspaceId}`;
  const children = async () => (await read(`${root}/folder?depth=1&root_view_id=${parentId}`)).children;
  const results = new Set();
  const edited = new Set();

  await withSignedInBrowser(browser, async ({ session, find, documentUrl }) => {
    const click = async (selector) => session('POST', `${await find(selector)}/click`, {});
    const hover = async (selector) => {
      const element = await find(selector);
      await session('POST', '/actions', {
        actions: [{ type: 'pointer', id: 'mouse', parameters: { pointerType: 'mouse' },
          actions: [{ type: 'pointerMove', duration: 100, x: 0, y: 0,
            origin: { [elementKey]: element.split('/').pop() } }] }],
      });
    };
    const evaluate = (script, ...args) => session('POST', '/execute/sync', { script, args });
    const editor = (id) => `#editor-${id}[contenteditable="true"]`;
    const navigate = (url) => session('POST', '/url', { url: String(url) });
    const viewUrl = (id) => new URL(`/app/${browser.workspaceId}/${id}`, browser.origin);
    const expectText = (selector, text) => eventually(
      () => evaluate('return document.querySelector(arguments[0])?.innerText.includes(arguments[1]);', selector, text),
      `Expected text inside ${selector}: ${text}`,
    );

    // Complete the password redirect before returning to this anchor between templates.
    await find(editor(browser.viewId));
    for (const template of catalog) {
      try {
        await navigate(documentUrl);
        await find(editor(browser.viewId));
        const add = `[data-add-page-to="${parentId}"]`;
        await hover(add);
        await click(add);
        const templateItem = await session('POST', '/element', {
          using: 'xpath', value: '//*[@role="menuitem" and normalize-space(.)="Studio templates"]',
        });
        await session('POST', `/element/${templateItem[elementKey]}/click`, {});
        await click(`[data-studio-category="${template.category}"]`);
        const choice = `[data-studio-template="${template.id}"]`;
        const option = await find(choice);
        assert.ok((await session('GET', `${option}/text`)).includes(template.title));
        await session('POST', `${option}/click`, {});

        const view = await eventually(async () => {
          const matches = (await children()).filter((item) => item.name === template.title);
          assert.ok(matches.length <= 1, 'The picker created duplicate children');
          return matches[0];
        }, 'The created view did not appear under the selected parent');
        assert.equal(view.parent_view_id, parentId);
        assert.equal(view.layout, template.layout === 'document' ? 0 : 1);
        results.add(view.view_id);

        if (template.layout === 'document') {
          const selector = editor(view.view_id);
          await find(selector);
          await eventually(() => evaluate(
            'const body = document.querySelector(arguments[0])?.innerText; return arguments[1].every(text => body?.includes(text));',
            selector, template.blocks.map((block) => block.text),
          ), 'The editor did not render every seeded block');
          if (!edited.has('document')) {
            const note = 'Studio QA saved this document edit.';
            await session('POST', `${await find(selector)}/value`, { text: note });
            const collab = `/api/workspace/v1/${browser.workspaceId}/collab/${view.view_id}/json?collab_type=0`;
            await eventually(async () => JSON.stringify((await read(collab)).collab).includes(note),
              'The document edit did not reach storage');
            await navigate(viewUrl(view.view_id));
            await expectText(selector, note);
            edited.add('document');
          }
        } else {
          const expectedPath = viewUrl(view.view_id).pathname;
          await eventually(async () => new URL(await session('GET', '/url')).pathname === expectedPath,
            'The picker did not navigate to the created grid');
          const database = (await read(`${root}/database`))
            .find((db) => db.views.some((entry) => entry.view_id === view.view_id));
          assert.ok(database, 'The grid has no registered database');
          const databasePath = `${root}/database/${database.id}`;
          const fields = await read(`${databasePath}/fields`);
          assert.deepEqual(fields.map((field) => field.name).sort(), template.fields.map((field) => field.name).sort());
          const nativeTypes = { text: 'RichText', select: 'SingleSelect', number: 'Number' };
          for (const spec of template.fields) {
            const field = fields.find((entry) => entry.name === spec.name);
            assert.equal(field.field_type, nativeTypes[spec.type], spec.name);
            if (spec.type === 'select') {
              assert.deepEqual(field.type_option.content?.options.map((option) => option.name), spec.options, spec.name);
            }
          }
          const primary = fields.find((field) => field.is_primary);
          assert.equal(primary?.name, template.fields[0].name);
          const rowPath = `${databasePath}/row`;
          const rows = await read(rowPath);
          assert.equal(rows.length, template.rows.length);
          const details = await read(`${rowPath}/detail?ids=${rows.map((row) => row.id).join(',')}`);
          assert.equal(details.length, template.rows.length);
          for (const expected of template.rows) {
            const saved = details.find((row) => row.cells[primary.name] === expected[0]);
            assert.ok(saved, `Missing sample row: ${expected[0]}`);
            assert.deepEqual(template.fields.map((field) => String(saved.cells[field.name])), expected);
          }
          await find('[data-testid="database-new-row"]');
          const first = details.find((row) => row.cells[primary.name] === template.rows[0][0]);
          await expectText(`[data-row-id="${first.id}"]`, template.rows[0][0]);

          if (!edited.has('grid')) {
            await click('[data-testid="database-new-row"]');
            const row = await eventually(async () => (await read(rowPath)).find((entry) => !rows.some(({ id }) => entry.id === id)),
              'The new row did not reach storage');
            const rowSelector = `[data-row-id="${row.id}"]`;
            await hover(rowSelector);
            await click(`${rowSelector} [data-testid="database-open-row"]`);
            const title = await find('[role="dialog"] textarea[placeholder="Untitled"]:not([readonly])');
            const sample = 'Studio QA saved this row';
            await session('POST', `${title}/value`, { text: sample + '\uE004' });
            await eventually(async () => (await read(`${rowPath}/detail?ids=${row.id}`))[0]?.cells[primary.name] === sample,
              'The edited row did not reach storage');
            await navigate(viewUrl(view.view_id));
            await expectText(rowSelector, sample);
            edited.add('grid');
          }
        }
        console.log(`Studio template created and opened: ${template.title} (${template.layout})`);
      } catch (error) {
        throw new Error(`Studio template "${template.title}": ${error.message}`, { cause: error });
      }
    }
  });
  assert.equal(results.size, catalog.length);
  assert.deepEqual([...edited].sort(), ['document', 'grid']);
}
