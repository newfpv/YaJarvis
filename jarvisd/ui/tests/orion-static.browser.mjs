import { after, before, test } from 'node:test';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { createServer } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

const { chromium } = createRequire(import.meta.url)('playwright');
let server, browser;

before(async () => {
  const mock = {
    name: 'orion-settings-api', enforce: 'pre',
    resolveId(id) {
      if (['#helpers/core.js', '#helpers/ask.js', '#state/panelState.js'].includes(id)) return '\0orion-static-api';
    },
    load(id) { if (id === '\0orion-static-api') return `
      export const S = { speaker: { model_id: window.model, clock_display: true }, settings: {} };
      export const speaker = { subscribe(fn) { fn(null); return () => {}; } };
      export function jelly() {}
      export function ask() {}
      export function toast() {}
      export function reload() {}
      export async function api(method, url, body) {
        window.requests.push({ method, url, body });
        if (method === 'GET' && url === '/api/ambilight') {
          if (window.failRead) { window.failRead = false; throw Error('offline'); }
          return { values: { ...window.values } };
        }
        if (method === 'POST' && url === '/api/ambilight/actions/status') return { message: 'OK' };
        if (method === 'POST' && url === '/api/ambilight/actions/preset-list') return { message: '[]' };
        if (method !== 'POST' || url !== '/api/ambilight/settings') throw Error('Unsupported: ' + url);
        if (window.failWrite) { window.failWrite = false; throw Error('offline'); }
        Object.assign(window.values, body);
        if ('brightness' in body) window.values.brightness = .42;
        return { values: { ...window.values } };
      }
    `; },
  };
  server = await createServer({ resolve: { alias: { '#components': process.cwd() + '/jarvisd/ui/src/components' } },
    cacheDir: tmpdir() + '/orion-static-vite', configFile: false, optimizeDeps: { entries: [] },
    plugins: [mock, svelte({ configFile: false })], server: { host: '127.0.0.1' } });
  await server.listen();
  browser = await chromium.launch({ executablePath: process.env.CHROMIUM });
});
after(async () => { await browser?.close(); await server?.close(); });

const initialZones = Array.from({ length: 12 }, (_, i) => '#' + String(i).padStart(6, '0'));
async function open(t, { model = 'station3', failRead = false, values = {} } = {}) {
  const p = await browser.newPage({ viewport: { width: 360, height: 800 } });
  t.after(() => p.close());
  p.setDefaultTimeout(5000);
  await p.route('**/fixture.html', async route => route.fulfill({ contentType: 'text/html',
    body: await server.transformIndexHtml('/fixture.html', `
      <main></main><script type="module">
        import { mount } from 'svelte';
        window.requests = [];
        window.model = ${JSON.stringify(model)};
        window.failRead = ${failRead};
        window.values = ${JSON.stringify({ enabled: false, scene: 'off', zones: JSON.stringify(initialZones), brightness: .25, ...values })};
        const { default: Lighting } = await import('/jarvisd/ui/src/routes/speaker/components/Lighting/Lighting.svelte');
        mount(Lighting, { target: document.querySelector('main'), props: { clockFields: () => {} } });
      </script>`)
  }));
  await p.goto(server.resolvedUrls.local[0] + 'fixture.html');
  await p.locator('#led-clock-music-display').waitFor({ timeout: 60000 });
  return p;
}

const button = (p, name) => p.getByRole('button', { name, exact: true });
const writes = p => p.evaluate(() => requests.filter(r => r.url === '/api/ambilight/settings').map(r => r.body));
const power = p => p.getByRole('switch', { name: 'Включить подсветку' });

async function openZones(p) {
  const settings = button(p, 'Настройки');
  if (await settings.count()) await settings.click();
  await p.locator('.amb summary').getByText('Цвета зон', { exact: true }).click();
}

test('Station 3 static lighting writes explicit power, a 12-color JSON string and normalized brightness', async t => {
  const p = await open(t);
  await power(p).check();
  await p.getByText('Сохранено', { exact: true }).waitFor();
  await openZones(p);
  assert.equal(await p.getByRole('group', { name: 'Зоны подсветки' }).getByRole('button').count(), 12);
  await button(p, 'Зона 11').click();
  const hex = p.getByRole('textbox', { name: 'Цвет зоны #RRGGBB' });
  assert.equal(await hex.inputValue(), initialZones[11]);
  await hex.fill('#ABCDEF');
  await button(p, 'Покрасить зону').click();
  const slider = p.getByRole('slider', { name: /Яркость/ });
  await slider.press('ArrowRight');
  await p.getByText('Сохранено', { exact: true }).waitFor();
  assert.equal(await slider.inputValue(), '42', 'the POST snapshot is authoritative');
  await power(p).uncheck();
  await p.getByText('Сохранено', { exact: true }).waitFor();
  assert.deepEqual(await writes(p), [
    { enabled: true, scene: 'static' },
    { zones: JSON.stringify([...initialZones.slice(0, 11), '#abcdef']) },
    { brightness: .26 }, { enabled: false },
  ]);
});

test('rear-light load and save failures can be retried; other models never request the API', async t => {
  const p = await open(t, { failRead: true });
  await p.getByRole('alert').getByText(/Не удалось загрузить подсветку: offline/).waitFor();
  await button(p, 'Повторить').click();
  await power(p).waitFor();
  await p.evaluate(() => window.failWrite = true);
  await power(p).check();
  await p.getByRole('alert').getByText(/Не сохранено: offline/).waitFor();
  assert.equal(await p.evaluate(() => values.enabled), false);
  await button(p, 'Повторить').click();
  await p.getByText('Сохранено', { exact: true }).waitFor();
  assert.equal(await p.evaluate(() => values.enabled), true);
  const other = await open(t, { model: 'mini3pro' });
  assert.equal(await power(other).count(), 0);
  assert.deepEqual(await other.evaluate(() => requests), []);
});

test('background scenes and automatic music write independent legacy settings', async t => {
  const p = await open(t, { values: { enabled: true, scene: 'static', auto_music: false } });
  for (const name of ['Свеча', 'Ночник', 'Дыхание', 'Поток', 'Цвета зон']) await button(p, name).click();
  await button(p, 'Музыка').click();
  for (const name of ['Цвета зон', 'Обложка трека', 'Тёплый свет', 'Своя палитра']) await button(p, name).click();
  await button(p, 'Настройки').click();
  await p.getByRole('switch', { name: /Светомузыка при воспроизведении/ }).check();
  await p.getByRole('heading', { name: 'Своя палитра', exact: true }).waitFor();
  await button(p, '+ Добавить цвет').click();
  await p.getByLabel('Цвет 4', { exact: true }).fill('#123456');
  await p.getByText('Сохранено', { exact: true }).waitFor();
  assert.deepEqual(await writes(p), [
    ...['candle', 'night', 'breathe', 'flow', 'static'].map(scene => ({ scene })),
    ...['palette', 'cover', 'warm', 'custom'].map(music_colors => ({ music_colors, music_shape: 'legacy' })),
    { auto_music: true },
    { music_palette: JSON.stringify(['#ff5a2a', '#2a8cff', '#7b2cff', '#ffffff']) },
    { music_palette: JSON.stringify(['#ff5a2a', '#2a8cff', '#7b2cff', '#123456']) },
  ]);
  assert.deepEqual(await p.evaluate(() => requests.filter(r =>
    r.url.startsWith('/api/ambilight/actions/') && !['status', 'preset-list'].includes(r.url.split('/').pop()))), []);
});

test('legacy music scene can change its pause scene without switching out of music', async t => {
  const p = await open(t, { values: { enabled: true, scene: 'music', idle_scene: 'night' } });
  await button(p, 'Настройки').click();
  const idle = p.getByLabel('Сцена на паузе');
  assert.equal(await idle.inputValue(), 'night');
  await idle.selectOption('flow');
  await p.getByText('На паузе вернётся сцена «Поток»').waitFor();
  assert.deepEqual(await writes(p), [{ idle_scene: 'flow' }]);
});
