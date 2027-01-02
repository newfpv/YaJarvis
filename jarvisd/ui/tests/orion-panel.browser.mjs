// Run from the repository root with Playwright and its Chromium installed:
// node --test jarvisd/ui/tests/orion-panel.browser.mjs
import { after, before, test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { createServer } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

const { chromium } = createRequire(import.meta.url)('playwright');
const mock = {
  name: 'orion-fixture', enforce: 'pre',
  resolveId(id) {
    if (id === '#helpers/ask.js') return process.cwd() + '/jarvisd/ui/src/helpers/ask.js';
    if (['#helpers/core.js', '#state/plugins.js', '#state/panelState.js'].includes(id)) return '\0fixture';
  },
  load(id) { if (id === '\0fixture') return `
    export const S = { speaker: { model_id: window.model, clock_display: true }, settings: { led: { music_display:'orion_wave' } } };
    export const speaker = { subscribe(fn) { fn(null); return () => {}; } };
    export function jelly() {}
    export function plSize() {}
    export function toast() {}
    export function reload() {}
    export async function api(method, url, body) {
      if (url === '/api/settings') { window.eq = body; return {}; }
      if (url === '/api/ambilight' && method === 'GET') {
        window.loads++;
        const values = { ...window.values };
        if (window.holdRead) await new Promise(resolve => window.releaseRead = resolve);
        return { values, enabled: true, running: true };
      }
      if (method !== 'POST' || !url.startsWith('/api/ambilight/')) throw Error(url);
      const action = url.split('/').pop();
      const data = body.value ? JSON.parse(body.value) : body;
      window.calls.push({ action, data });
      if (window.fail && action === 'settings') { window.fail = false; throw Error('offline'); }
      if (action === 'settings') {
        if (window.writing) window.overlap = true;
        window.writing = true;
        if (window.delay) await new Promise(resolve => setTimeout(resolve, 200));
        window.writing = false;
        window.values = {...window.values,...body};
        return {values:window.values};
      }
      if (body.step !== 'data') throw Error('missing data');
      if (action === 'preset-rename') window.presetName = data.new_name;
      if (action === 'preset-list') return { message: JSON.stringify(data.name ? { music_shape: 'solid', music_anim_colors: ['#123456','#abcdef'], brightness: .9 } : [window.presetName || 'Моя']) };
      if (action === 'music-meter') {
        if (window.reading) window.overlap = true;
        window.reading = true;
        await new Promise(resolve => setTimeout(resolve, 320));
        window.reading = false;
        return { message: '{"available":false}' };
      }
      return { message: 'OK' };
    }`; },
};
let server, browser;
before(async () => {
  server = await createServer({ resolve: { alias: { '#components': process.cwd() + '/jarvisd/ui/src/components' } }, cacheDir: tmpdir() + '/orion-panel-vite', configFile: false, optimizeDeps: { entries: [] }, plugins: [mock, svelte({ configFile: false })], server: { host: '127.0.0.1' } });
  await server.listen();
  browser = await chromium.launch({ executablePath: process.env.CHROMIUM });
});
after(async () => {
  await browser?.close();
  await server?.close();
});

async function open(t, values = {}, model = 'station3', clock = false) {
  const page = await browser.newPage({ viewport: { width: 360, height: 800 } });
  t.after(() => page.close());
  if (clock) await page.clock.install();
  page.setDefaultNavigationTimeout(60000);
  page.setDefaultTimeout(5000);
  await page.route('**/fixture.html', async route => route.fulfill({ contentType: 'text/html',
    body: await server.transformIndexHtml('/fixture.html', `
      <body><div class="app" id="app"><aside class="side"></aside><div class="settings-frame">
        <main class="view settings-list pinned-page" data-route="speaker" id="view"></main>
      </div></div><script type="module">
        import '/jarvisd/ui/src/app.css';
        import '/jarvisd/ui/src/interface.css';
        import '/jarvisd/ui/src/preferences.css';
        import { mount } from 'svelte';
        window.calls = []; window.loads = 0;
        window.model = ${JSON.stringify(model)};
        window.values = {enabled:true,...${JSON.stringify(values)}};
        const { default: Panel } = await import('/jarvisd/ui/src/routes/speaker/components/Lighting/Lighting.svelte');
        const { default: Ask } = await import('/jarvisd/ui/src/components/Ask.svelte');
        mount(Ask, {target: document.body});
        mount(Panel, {target: document.querySelector('main'), props: { clockFields: () => {} }});
      </script>`)
  }));
  await page.goto(server.resolvedUrls.local[0] + 'fixture.html');
  await page.locator('#led-clock-music-display').waitFor({state:'attached',timeout:60000});
  if (model === 'station3') await page.locator('.amb nav').waitFor();
  return page;
}

const button = (p, name) => p.getByRole('button', { name, exact: true });
const writes = p => p.evaluate(() => calls.filter(c => c.action === 'settings').map(c => c.data));

test('daily controls save scoped changes, report failure and retry', async t => {
  const p = await open(t);
  assert.deepEqual(await p.locator('.amb nav button').allTextContents(), ['Свет', 'Музыка', 'Редактор', 'Настройки']);
  await p.evaluate(() => window.fail = true);
  await button(p, 'Дыхание').click();
  await p.getByRole('alert').getByText(/Не сохранено: offline/).waitFor();
  assert.equal(await p.getByText('Сохранено', {exact:true}).count(), 0);
  await button(p, 'Повторить').click();
  await button(p, 'Настройки').click();
  await p.getByRole('slider', { name: /Яркость/ }).press('ArrowRight');
  await p.getByText('Фон · Дыхание').waitFor();
  await p.getByText('Сохранено', {exact:true}).waitFor();
  await button(p, 'Свет').click();
  await button(p, 'Цвета зон').click();
  await button(p, 'Настройки').click();
  await p.getByText('Цвета зон', {exact:true}).click();
  await button(p, 'Залить градиентом').click();
  const patches = await writes(p);
  assert.deepEqual(patches.slice(0, 4), [{scene:'breathe'}, {scene:'breathe'}, {brightness:.26}, {scene:'static'}]);
  assert.equal(JSON.parse(patches[4].zones).length, 12);
  assert.equal(await p.evaluate(() => document.body.scrollWidth <= innerWidth), true);
});

test('a scene edit does not replay failed brightness over a voice change', async t => {
  const p = await open(t);
  await button(p, 'Настройки').click();
  await p.evaluate(() => window.fail = true);
  await p.getByRole('slider', { name: /Яркость/ }).press('ArrowRight');
  const alert = p.getByRole('alert').getByText(/Не сохранено: offline/);
  await alert.waitFor();

  await p.evaluate(() => values.brightness = .71);
  await button(p, 'Свет').click();
  await button(p, 'Ночник').click();
  await p.waitForFunction(() => values.scene === 'night');
  assert.deepEqual(await writes(p), [{ brightness: .26 }, { scene: 'night' }]);
  assert.equal(await p.evaluate(() => values.brightness), .71);
  await alert.waitFor();
  assert.equal(await p.getByText('Сохранено', { exact: true }).count(), 0);

  await button(p, 'Повторить').click();
  await p.getByText('Сохранено', { exact: true }).waitFor();
  assert.deepEqual(await writes(p), [{ brightness: .26 }, { scene: 'night' }, { brightness: .26 }]);
  assert.equal(await p.evaluate(() => values.brightness), .26);
});

test('standard mode, animated effects and legacy return scene remain independent', async t => {
  const p = await open(t, {scene: 'music', idle_scene: 'night'});
  await button(p, 'Музыка').click();
  await button(p, 'Настройки').click();
  await p.getByText('На паузе вернётся сцена «Ночник»').waitFor();
  await button(p, 'Музыка').click();
  await button(p, 'Неон').click();
  await button(p, 'Своя палитра').click();
  await button(p, 'Настройки').click();
  await button(p, '+ Добавить цвет').click();
  const patches = await writes(p);
  assert.equal(patches[0].music_shape, 'alternating');
  assert.equal(patches[0].music_sync, 'beat');
  assert.equal(patches[0].auto_music, true);
  assert.deepEqual(patches[1], { music_shape: 'legacy', music_colors: 'custom' });
  assert.equal(JSON.parse(patches[2].music_palette).length, 4);
  assert.equal(await button(p, 'Удалить').count(), 0);
  assert.equal(await button(p, 'Переименовать').count(), 0);
});

test('copy to a draft, save and activate separately without importing global brightness', async t => {
  const p = await open(t);
  await button(p, 'Музыка').click();
  await button(p, 'Действия: Моя').click();
  await button(p, 'Копия').click();
  const name = p.getByLabel('Имя эффекта');
  assert.notEqual(await name.inputValue(), 'Моя');
  await name.fill('Новая');
  await button(p, 'Свет').click();
  await button(p, 'Редактор').click();
  assert.equal(await name.inputValue(), 'Новая');
  await button(p, 'В мои эффекты').click();
  await p.waitForFunction(() => calls.some(c => c.action === 'preset-save'));
  assert.deepEqual(await writes(p), []);
  const save = await p.evaluate(() => calls.find(c => c.action === 'preset-save').data);
  assert.equal(save.settings.music_sync, 'beat');
  assert.equal(save.name, 'Новая');
  assert.equal(save.settings.brightness, .25);
  await button(p, 'Для музыки').click();
  const [effect] = await writes(p);
  assert.equal(effect.music_shape, 'solid');
  assert.equal(effect.auto_music, true);
  assert.equal('brightness' in effect, false);
  await button(p, 'Музыка').click();
  await button(p, 'Действия: Моя').click();
  await button(p, 'Переименовать').click();
  await p.getByRole('textbox', { name: 'Новое имя эффекта' }).fill('Другое');
  await button(p, 'Сохранить').click();
  await button(p, 'Действия: Другое').click();
  await button(p, 'Удалить').click();
  const dialog = p.getByRole('dialog', { name: 'Удалить эффект «Другое»?' });
  await button(dialog, 'Отмена').click();
  assert.equal(await p.evaluate(() => calls.some(c => c.action === 'preset-delete')), false);
  await button(p, 'Действия: Другое').click();
  await button(p, 'Удалить').click();
  await button(dialog, 'Удалить').click();
  await p.waitForFunction(() => calls.some(c => c.action === 'preset-delete'));
  assert.deepEqual(await p.evaluate(() => calls.filter(c => ['preset-rename', 'preset-delete'].includes(c.action))), [
    {action: 'preset-rename', data: {name: 'Моя', new_name: 'Другое'}}, {action: 'preset-delete', data: {name: 'Другое'}},
  ]);
});

test('only a music trial polls; no concurrent reads, stop on tab change', async t => {
  const p = await open(t);
  await button(p, 'Редактор').click();
  await button(p, 'Без музыки').click();
  await p.waitForFunction(() => calls.some(c => c.action === 'preview-start' && c.data.mode === 'silent'));
  const count = () => p.evaluate(() => calls.filter(c => c.action === 'music-meter').length);
  assert.equal(await count(), 0);
  await button(p, 'С музыкой').click();
  await p.waitForFunction(() => calls.filter(c => c.action === 'music-meter').length >= 2);
  await button(p, 'Свет').click();
  await p.waitForFunction(() => calls.filter(c => c.action === 'preview-stop').length === 2);
  const stopped = await count();
  await p.waitForTimeout(700);
  assert.equal(await count(), stopped);
  assert.equal(await p.evaluate(() => !!window.overlap), false);
  assert.deepEqual(await writes(p), []);
});

test('settings serialize across slow responses without remounting the panel', async t => {
  const p = await open(t);
  await p.evaluate(() => window.delay = true);
  await button(p, 'Дыхание').click();
  await button(p, 'Ночник').click();
  await p.waitForFunction(() => values.scene === 'night');
  assert.equal(await p.evaluate(() => !!window.overlap), false);
  assert.equal(await button(p,'Ночник').getAttribute('aria-pressed'),'true');
});

test('external settings update controls and stop an ineligible trial without losing the draft', async t => {
  const p = await open(t, {}, 'station3', true);
  await button(p, 'Редактор').click();
  await p.getByLabel('Форма').selectOption('solid');
  await p.getByLabel('Имя эффекта').fill('Черновик');
  await button(p, 'Без музыки').click();
  await p.getByText('Колонка приняла пробу без музыки').waitFor();
  await p.evaluate(() => Object.assign(values, { brightness: .71, music_shape: 'rainbow' }));
  await p.clock.fastForward(5000);
  await p.clock.runFor(250);
  assert.equal(await button(p, 'Без музыки').getAttribute('aria-pressed'), 'true');
  assert.equal(await p.evaluate(() => calls.filter(c => c.action === 'preview-start').length), 1);
  await p.getByLabel('Движение').selectOption('wave');
  await p.clock.runFor(250);
  const updates = await p.evaluate(() => calls.filter(c => c.action === 'preview-start').map(c => c.data));
  assert.equal(updates.length, 2);
  assert.equal(updates[0].id, updates[1].id);
  assert.equal(updates[1].settings.brightness, .25, 'the running trial keeps its original brightness');
  await p.evaluate(() => Object.assign(values, { scene: 'off', enabled: false }));
  await p.clock.fastForward(5000);
  await p.waitForFunction(() => calls.some(c => c.action === 'preview-stop'));
  assert.ok(await button(p, 'С музыкой').isDisabled());
  assert.ok(await button(p, 'Без музыки').isDisabled());
  assert.equal(await p.getByRole('switch', { name: 'Включить подсветку' }).isChecked(), false);
  assert.equal(await p.getByLabel('Форма').inputValue(), 'solid');
  assert.equal(await p.getByLabel('Имя эффекта').inputValue(), 'Черновик');
  await button(p, 'Настройки').click();
  await p.getByRole('heading', { name: /Музыка · Радуга/ }).waitFor();
  assert.equal(await p.getByRole('slider', { name: /Яркость/ }).inputValue(), '71');
  await p.evaluate(() => Object.assign(values, { scene: 'night', enabled: true }));
  await p.clock.fastForward(5000);
  await p.getByText('Фон · Ночник').waitFor();
  await button(p, 'Редактор').click();
  assert.equal(await button(p, 'Без музыки').isEnabled(), true);
  assert.deepEqual(await writes(p), []);
});

test('polling preserves failed fields, merges external fields and drops a read older than retry', async t => {
  const p = await open(t, {}, 'station3', true);
  await p.evaluate(() => window.fail = true);
  await button(p, 'Дыхание').click();
  await button(p, 'Повторить').waitFor();
  await p.evaluate(() => Object.assign(values, { scene: 'night', enabled: false }));
  await p.clock.fastForward(5000);
  await p.getByRole('switch', { name: 'Включить подсветку', checked: false }).waitFor();
  assert.equal(await button(p, 'Дыхание').getAttribute('aria-pressed'), 'true');
  assert.equal(await p.getByText('Сохранено', {exact:true}).count(), 0);

  await p.evaluate(() => { window.holdRead = true; values.enabled = true; });
  await p.clock.fastForward(5000);
  await p.waitForFunction(() => window.releaseRead);
  await p.evaluate(() => values.enabled = false);
  await button(p, 'Повторить').click();
  await p.getByText('Сохранено', { exact: true }).waitFor();
  await p.evaluate(async () => { window.holdRead = false; window.releaseRead(); await Promise.resolve(); });
  assert.equal(await p.getByRole('switch', { name: 'Включить подсветку' }).isChecked(), false);
  assert.equal(await button(p, 'Дыхание').getAttribute('aria-pressed'), 'true');
  assert.deepEqual(await writes(p), [{ scene: 'breathe' }, { scene: 'breathe' }]);
  await p.evaluate(() => values.scene = 'night');
  await p.clock.fastForward(5000);
  await p.locator('button[aria-label="Ночник"][aria-pressed="true"]').waitFor();
});

test('polling preserves an unsubmitted zone color and applies it to the latest other zones', async t => {
  const p = await open(t, {}, 'station3', true);
  await button(p, 'Настройки').click();
  await p.getByText('Цвета зон', {exact:true}).click();
  const hex = p.getByRole('textbox', { name: 'Цвет зоны #RRGGBB' });
  await hex.fill('#112233');
  await p.evaluate(() => values.zones = Array(12).fill('#cccccc'));
  await p.clock.fastForward(5000);
  await p.waitForFunction(() => document.querySelector('.amb-z').style.background === 'rgb(204, 204, 204)');
  assert.equal(await hex.inputValue(), '#112233');
  await hex.press('Enter');
  const [patch] = await writes(p);
  assert.deepEqual(JSON.parse(patch.zones), ['#112233', ...Array(11).fill('#cccccc')]);
});

test('rear scenes are independent of the front EQ and absent on other models', async t => {
  const p = await open(t);
  const eq = p.locator('#led-clock-music-display');
  await button(p,'Поток').click();
  assert.equal(await eq.inputValue(),'orion_wave');
  await eq.selectOption('orion_mirror');
  assert.deepEqual(await p.evaluate(() => window.eq), {led:{music_display:'orion_mirror'}});
  assert.deepEqual(await writes(p), [{scene:'flow'}]);
  const other = await open(t,{},'mini3pro');
  assert.equal(await other.locator('.amb').count(),0);
  assert.equal(await other.evaluate(() => window.loads),0);
});

test('using a saved draft shows its name; editing it no longer claims the saved identity', async t => {
  const p = await open(t);
  await button(p, 'Музыка').click();
  await button(p, 'Действия: Моя').click();
  await button(p, 'Изменить').click();
  await button(p, 'Для музыки').click();
  assert.equal(await button(p, 'Моя').getAttribute('aria-pressed'), 'true');
  await button(p, 'Редактор').click();
  await p.getByText('Настройки анимации').click();
  await p.getByRole('slider', { name: /Скорость/ }).press('ArrowRight');
  assert.equal((await writes(p)).length, 1);
  await button(p, 'Для музыки').click();
  assert.equal(await button(p, 'Моя').getAttribute('aria-pressed'), 'false');
});
test('daily tabs are palettes only, with lazy named colors and separate settings', async t => {
  const p = await open(t);
  assert.equal(await p.evaluate(() => calls.some(c => c.action === 'preset-list')), false);
  for (const width of [320,390,960,1440]) {
    await p.setViewportSize({width,height:800});
    for (const tab of ['Свет','Музыка','Настройки','Редактор']) {
      await button(p,tab).click();
      assert.ok(await p.locator('.amb').evaluate(n => n.scrollWidth <= n.clientWidth), `${tab} ${width}`);
      if (process.env.ORION_SHOTS) {
        await p.locator('.amb nav').evaluate(n => n.scrollIntoView({block:'start'}));
        await p.screenshot({path: `${process.env.ORION_SHOTS}/${width}-${tab}.png`});
      }
      if (tab === 'Настройки') {
        await p.getByRole('slider',{name:/Яркость/}).waitFor();
        await p.getByText('Диагностика').waitFor();
      } else if (tab === 'Редактор') {
        await p.getByText('Настройки анимации').click();
      } else {
        if (tab === 'Музыка') {
          await button(p,'Моя').scrollIntoViewIfNeeded();
          await p.waitForFunction(() => [...document.querySelectorAll('.grid i')].some(i => i.style.background.includes('18, 52, 86')));
        }
        assert.equal(await p.locator('.amb input:not([type=checkbox]), .amb select').count(),0);
        assert.equal(await button(p,'Изменить').count(),0);
        assert.ok(await p.locator('.grid i').count() >= 5);
      }
      assert.ok(await p.evaluate(() => document.documentElement.scrollWidth <= innerWidth),`${tab} ${width}`);
    }
  }
  assert.deepEqual(await writes(p),[]);
});

test('trials and presets stay separate from active settings', async t => {
  const p = await open(t);
  await button(p,'Музыка').click();
  await button(p,'Неон').click();
  await button(p,'Настройки').click();
  await p.getByLabel('Характер реакции', {exact:true}).selectOption('energy');
  await button(p,'Редактор').click();
  await p.getByText('Настройки анимации').click();
  const mode = p.getByLabel('Характер реакции');
  assert.equal(await mode.inputValue(),'beat');
  await mode.selectOption('energy');
  await button(p,'С музыкой').click();
  await p.getByLabel('Имя эффекта').fill('Новая');
  await button(p,'В мои эффекты').click();
  await p.waitForFunction(() => calls.some(c => c.action === 'preset-save'));
  const payloads = await p.evaluate(() => calls.filter(c => ['preview-start','preset-save'].includes(c.action)).map(c => c.data.settings));
  assert.equal(payloads.length,2);
  for (const payload of payloads) assert.equal(payload.music_sync, 'energy');
  const patches = await writes(p);
  assert.equal(patches[0].music_sync,'beat');
  assert.deepEqual(patches.slice(1),[{music_sync:'energy'}]);
});

test('JSON import and export affect the draft only', async t => {
  const p = await open(t);
  await button(p,'Редактор').click();
  await p.getByLabel('Имя эффекта').fill('Луна');
  const event = p.waitForEvent('download');
  await button(p,'Экспорт JSON').click();
  const download = await event;
  await p.getByLabel('Имя эффекта').fill('');
  await p.locator('.amb input[type=file]').setInputFiles(await download.path());
  await p.waitForFunction(() => document.querySelector('.amb .name').value === 'Луна');
  assert.deepEqual(await writes(p),[]);
  assert.equal(await p.evaluate(() => calls.some(c => c.action === 'preset-save')),false);
});

test('imported non-default sensitivity and smoothing survive activation', async t => {
  const p = await open(t);
  await button(p, 'Редактор').click();
  const settings = { music_shape: 'solid', music_motion: 'flow', music_anim_colors: ['#ff0000', '#0000ff'],
    music_speed: 1, music_react: .5, music_sensitivity: 4, music_smooth: .0037 };
  await p.locator('.amb input[type=file]').setInputFiles({ name: 'effect.json', mimeType: 'application/json',
    buffer: Buffer.from(JSON.stringify({name: 'Импорт', settings})) });
  await p.getByText(/Файл загружен в черновик/).waitFor();
  await p.getByText('Настройки анимации').click();
  assert.equal(await p.locator('#orion-music_sensitivity').inputValue(), '4');
  assert.equal(await p.locator('#orion-music_smooth').inputValue(), '0.0037');
  await button(p, 'Для музыки').click();
  const [patch] = await writes(p);
  assert.equal(patch.music_sensitivity, 4);
  assert.equal(patch.music_smooth, .0037);
});

test('changing a named effect updates the same trial, not the original or active scene', async t => {
  const p = await open(t);
  await button(p,'Музыка').click();
  await button(p,'Действия: Моя').click();
  await button(p,'Изменить').click();
  await button(p,'Без музыки').click();
  await p.getByLabel('Движение').selectOption('wave');
  await p.waitForFunction(() => calls.filter(c => c.action === 'preview-start').length === 2);
  await button(p,'Стоп').click();
  await button(p,'В мои эффекты').click();
  await p.getByText(/Это имя уже занято/).waitFor();
  await p.getByLabel('Имя эффекта').fill('Новая волна');
  await button(p,'В мои эффекты').click();
  const [start,update,stop,save] = await p.evaluate(() => calls
    .filter(c => c.action.startsWith('preview-') || c.action === 'preset-save').map(c => c.data));
  assert.equal(start.id, update.id);
  assert.equal(start.id, stop.id);
  assert.equal(save.name,'Новая волна');
  assert.equal(save.settings.music_motion,'wave');
  assert.deepEqual(save.settings,update.settings);
  assert.deepEqual(await writes(p),[]);
});

test('off scene blocks both station trials even with the power toggle on', async t => {
  const p = await open(t,{scene:'off'});
  await button(p,'Редактор').click();
  assert.ok(await button(p,'Без музыки').isDisabled());
  assert.ok(await button(p,'С музыкой').isDisabled());
});

test('music tab is one gallery of equal effects with descriptions and matching swatches', async t => {
  const p = await open(t);
  await button(p, 'Музыка').click();
  await p.getByRole('heading', { name: 'Готовые эффекты' }).waitFor();
  assert.equal(await p.getByText('Стандартная светомузыка', { exact: true }).count(), 0);
  assert.equal(await p.getByText(/Анимации ·/).count(), 0);
  const grid = p.locator('.amb section').first().locator('.grid');
  const cards = grid.locator('button.effect');
  assert.deepEqual(await cards.evaluateAll(nodes => nodes.map(n => n.getAttribute('aria-label'))),
    ['Обложка трека', 'Тёплый свет', 'Цвета зон', 'Своя палитра', 'Неон', 'Закат', 'Пульс', 'Радуга']);
  assert.deepEqual(await cards.evaluateAll(nodes => nodes.map(n => n.querySelector('small')?.textContent.trim())),
    ['Цвета обложки, плавно под музыку', 'Янтарное свечение без резких вспышек', '12 ваших цветов из вкладки «Свет»',
      '1–6 цветов, выбранных вами', 'Голубой и розовый, мягкая пульсация', 'Оранжевый к фиолетовому, плавное течение',
      'Фиолетовая волна в такт музыке', 'Плавный перелив радуги']);
  assert.equal(await grid.locator('.card-effect').count(), 4);
  assert.equal(await grid.locator('.more').count(), 4);
  for (const width of [360, 1280]) {
    await p.setViewportSize({ width, height: 900 });
    const sizes = await cards.evaluateAll(nodes => nodes.map(n => ({
      swatch: n.querySelector('i').offsetWidth,
      inset: parseFloat(getComputedStyle(n).paddingLeft),
      menu: n.parentElement.querySelector('.more')?.offsetHeight ?? 0,
    })));
    assert.ok(sizes.every(s => Math.abs(s.swatch - sizes[0].swatch) <= 1), 'equal swatches with and without actions');
    assert.ok(sizes.every(s => s.inset >= 8), 'card padding survives global panel styles');
    assert.ok(sizes.slice(4).every(s => s.menu >= 36 && s.menu <= 44), 'compact actions');
  }
  const swatches = await cards.evaluateAll(nodes => Object.fromEntries(nodes.map(n => [n.getAttribute('aria-label'), n.querySelector('i').style.background])));
  assert.match(swatches['Обложка трека'], /103, 58, 196/);
  assert.match(swatches['Тёплый свет'], /255, 87, 43/);
  assert.match(swatches['Тёплый свет'], /255, 212, 136/);
  assert.match(swatches['Цвета зон'], /255, 112, 48/);
  assert.match(swatches['Цвета зон'], /0, 96, 128/);
  assert.match(swatches['Своя палитра'], /255, 90, 42/);
  assert.equal(swatches['Своя палитра'].split('123, 44, 255').length - 1, 2);
  assert.match(swatches['Неон'], /0, 217, 255/);
  assert.match(swatches['Неон'], /255, 37, 168/);
  assert.match(swatches['Закат'], /255, 179, 71/);
  assert.match(swatches['Закат'], /142, 45, 226/);
  assert.match(swatches['Пульс'], /53, 0, 109/);
  assert.match(swatches['Радуга'], /255, 0, 0/);
  assert.match(swatches['Радуга'], /255, 0, 255/);
});

test('light scenes have descriptions and static scene is Цвета зон', async t => {
  const p = await open(t);
  const cards = p.locator('.amb section').first().locator('button.effect');
  assert.deepEqual(await cards.evaluateAll(nodes => nodes.map(n => n.getAttribute('aria-label'))),
    ['Свеча', 'Дыхание', 'Поток', 'Ночник', 'Цвета зон']);
  assert.deepEqual(await cards.evaluateAll(nodes => nodes.map(n => n.querySelector('small')?.textContent.trim())),
    ['Живое пламя, тёплый свет', 'Плавное свечение выбранным цветом', 'Цвета зон медленно перетекают',
      'Тусклый оранжевый свет', '12 ваших цветов без движения']);
});

test('settings shows saving state, separates music and palette, and has no duplicate scene select', async t => {
  const p = await open(t, { music_shape: 'legacy', music_colors: 'custom' });
  await button(p, 'Настройки').click();
  await p.getByText('Сохранено', { exact: true }).waitFor();
  await p.getByRole('heading', { name: 'Музыка · Своя палитра' }).waitFor();
  await p.getByText('Выберите анимацию во вкладке «Музыка», чтобы настроить скорость и реакцию.').waitFor();
  await p.getByRole('heading', { name: 'Своя палитра', exact: true }).waitFor();
  await p.getByText('Быстрые палитры', { exact: true }).waitFor();
  assert.equal(await p.getByText('Режим', { exact: true }).count(), 0);
  for (const name of ['Тепло', 'Неон', 'Закат', 'Океан']) assert.equal(await button(p, `Палитра ${name}`).count(), 1);
});
