// Run from the repository root with Playwright and its Chromium installed:
// node --test jarvisd/ui/tests/orion-editor.browser.mjs
import { after, before, test } from 'node:test';
import assert from 'node:assert/strict';
import { tmpdir } from 'node:os';
import { createRequire } from 'node:module';
import { createServer } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

const { chromium } = createRequire(import.meta.url)('playwright');
const settings = {
  music_shape: 'gradient', music_motion: 'static', music_anim_colors: ['#ff0000', '#0000ff'],
  music_sync: 'beat', music_speed: 1, music_react: 1, music_sensitivity: 1, music_smooth: 0, brightness: 1, gamma: 1,
};
let server, browser;
before(async () => {
  server = await createServer({
    cacheDir: tmpdir() + '/orion-editor-vite', configFile: false,
    optimizeDeps: { entries: [] }, plugins: [svelte({ configFile: false })],
    server: { host: '127.0.0.1' },
  });
  await server.listen();
  browser = await chromium.launch({ executablePath: process.env.CHROMIUM });
});
after(async () => {
  await browser?.close();
  await server?.close();
});

async function open(t, clock = false) {
  const page = await browser.newPage();
  t.after(() => page.close());
  if (clock) await page.clock.install();
  page.setDefaultNavigationTimeout(60000);
  page.setDefaultTimeout(5000);
  await page.route('**/fixture.html', async route => route.fulfill({ contentType: 'text/html',
    body: await server.transformIndexHtml('/fixture.html', `
      <body style="margin:32px"><script type="module">
        import '/jarvisd/ui/src/app.css';
        import { mount } from 'svelte';
        import { createSubscriber } from 'svelte/reactivity';
        import Editor from '/jarvisd/ui/src/routes/speaker/components/Lighting/OrionEditor.svelte';
        window.patches = [];
        let settings = ${JSON.stringify(settings)}, meter = null;
        window.update = (patch, signal = meter) => {
          settings = { ...settings, ...patch };
          meter = signal;
          rerender();
        };
        let rerender;
        const track = createSubscriber(fn => { rerender = fn });
        mount(Editor, { target: document.body, props: {
          get settings() { track(); return settings }, get meter() { track(); return meter },
          onchange(patch) { patches.push(patch); update(patch) }
        }});
      </script>`)
  }));
  await page.goto(server.resolvedUrls.local[0] + 'fixture.html');
  await page.waitForFunction(() => window.patches);
  return page;
}

test('all twelve zones run vertically from 0 without horizontal overflow', async t => {
  const page = await open(t);
  for (const width of [320, 390, 960]) {
    await page.setViewportSize({ width, height: 800 });
    const zones = await page.locator('.zone').evaluateAll(nodes => nodes.map(n => [n.textContent.trim(), n.offsetTop]));
    assert.equal(zones.length, 12);
    zones.forEach(([label, y], i) => {
      assert.equal(label, String(i));
      if (i) assert.ok(y > zones[i - 1][1]);
    });
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  }
});
test('simulation pauses, seeks and changes source without editing settings', async t => {
  const page = await open(t);
  assert.match(await page.locator('body').innerText(), /Симуляция/);
  await page.getByText('Пауза', { exact: true }).click();
  const seek = page.getByLabel('Время, с');
  await seek.press('End');
  await page.getByLabel('Сигнал').selectOption('quiet');
  assert.equal(await page.locator('meter').getAttribute('value'), '0');
  await page.getByLabel('Сигнал').selectOption('steady');
  assert.equal(await page.locator('meter').getAttribute('value'), '0.65');
  assert.equal(await seek.inputValue(), '60');
  await page.getByText('Продолжить').click();
  await page.waitForFunction(() => document.querySelector('#orion-seek').valueAsNumber < 60);
  assert.deepEqual(await page.evaluate(() => patches), []);
});
test('trial measures only station audio, glows smoothly and accents new beats', async t => {
  const page = await open(t);
  const sample = { available: true, playing: true, level: .42, kick: 1, beat_count: 7 };
  const send = patch => page.evaluate(m => update({}, m), { ...sample, ...patch });
  const beat = page.getByText('Удар', { exact: true });
  const light = page.locator('.zone i').first();
  const color = () => light.evaluate(node => node.style.backgroundColor);
  await send({});
  await page.waitForTimeout(100);
  const base = await color();
  assert.notEqual(base, 'rgb(0, 0, 0)', 'steady music keeps a smooth glow');
  assert.equal(await page.locator('meter').getAttribute('value'), '0.42');
  assert.equal(await page.locator('#orion-seek').count(), 0);
  assert.equal(await beat.isVisible(), false, 'a stale kick is not a new beat');
  await send({ kick: 0 });
  await page.waitForTimeout(80);
  assert.equal(await color(), base, 'kick without a counter edge does not flash');
  await send({ beat_count: 8, kick: 0 });
  assert.equal(await beat.isVisible(), true);
  await page.waitForTimeout(80);
  assert.notEqual(await color(), base, 'a new beat brightens the glow');
  await beat.waitFor({ state: 'hidden' });
  await send({ beat_count: 8 });
  assert.equal(await beat.isVisible(), false);
  await page.waitForTimeout(150);
  assert.notEqual(await color(), 'rgb(0, 0, 0)', 'the glow returns between beats');
  await send({ playing: false, beat_count: 9 });
  assert.equal(await beat.isVisible(), false);
  assert.match(await page.locator('body').innerText(), /Нет воспроизведения/);
  await page.evaluate(() => update({}, { available: false }));
  assert.equal(await page.locator('meter').count(), 0);
  assert.match(await page.locator('body').innerText(), /недоступен/);
  assert.equal(await color(), 'rgb(0, 0, 0)');
  await page.evaluate(() => update({}, null));
  assert.equal(await page.locator('#orion-seek').count(), 1);
});
test('energy follows the level and accents counter edges smoothly', async t => {
  const page = await open(t);
  const values = await page.evaluate(async () => {
    const sample = async (beat_count, level, kick) => {
      update({ music_sync: 'energy', music_shape: 'solid', music_smooth: 0 },
        { available: true, playing: true, beat_count, level, kick });
      await Promise.resolve();
      return document.querySelector('.zone i').style.backgroundColor;
    };
    return [await sample(7, 0, 1), await sample(7, 1, 1), await sample(8, 1, 0),
      await sample(8, 0, 1), await sample(9, .1, 0), await sample(9, 1, 1),
      await sample(undefined, 0, 1), await sample(10, 0, 1)];
  });
  assert.deepEqual(values, [0, 184, 255, 102, 120, 255, 0, 0].map(v => `rgb(${v}, 0, 0)`));
});
test('live smoothing interpolates RGB instead of changing the incoming level', async t => {
  const page = await open(t, true);
  const sample = { available: true, playing: true, beat_count: 7, level: 0 };
  await page.evaluate(m => update({ music_smooth: .5 }, m), sample);
  await page.clock.runFor(64);
  await page.evaluate(m => update({}, { ...m, level: 1 }), sample);
  await page.clock.runFor(64);
  const red = () => page.locator('.zone i').first().evaluate(n => Number(n.style.backgroundColor.match(/\d+/)[0]));
  const ramp = await red();
  assert.ok(ramp > 0 && ramp < 180, `interpolated red: ${ramp}`);
  await page.evaluate(() => update({ music_smooth: 0 }));
  assert.equal(await red(), 180);
});
for (const mode of ['beat', 'energy']) test(`live ${mode} smoothing edit does not revive an expired hit`, async t => {
  const page = await open(t);
  await page.evaluate(music_sync => update({ music_sync }), mode);
  await page.setViewportSize({ width: 360, height: 800 });
  await page.getByText('Настройки анимации').click();
  const smooth = page.locator('#orion-music_smooth');
  const send = count => page.evaluate(beat_count => update({}, { available: true, playing: true, beat_count }), count);
  const color = () => page.locator('.zone i').first().evaluate(node => node.style.backgroundColor);
  const dark = 'rgb(0, 0, 0)';
  await send(1);
  await send(2);
  assert.notEqual(await color(), dark);
  await page.waitForFunction(() => document.querySelector('.zone i').style.backgroundColor === 'rgb(0, 0, 0)');
  await smooth.press('End');
  assert.equal(await color(), dark, 'changing smoothing must not revive an expired hit');
  await send(3);
  await page.waitForFunction(() => document.querySelector('.zone i').style.backgroundColor !== 'rgb(0, 0, 0)');
});
test('live beat mode ignores kick when the counter disappears', async t => {
  const page = await open(t);
  const sample = { available: true, playing: true, kick: 1 };
  const send = meter => page.evaluate(m => update({}, m), meter);
  await send({ ...sample, beat_count: 7 });
  await send({ ...sample, beat_count: 8 });
  await send(sample);
  const light = page.locator('.zone i').first();
  assert.equal(await light.evaluate(node => node.style.backgroundColor), 'rgb(0, 0, 0)');
  await send({ ...sample, beat_count: 10 });
  assert.equal(await light.evaluate(node => node.style.backgroundColor), 'rgb(0, 0, 0)');
});
test('construction emits only edited animation fields and follows replacement settings', async t => {
  const page = await open(t);
  await page.setViewportSize({ width: 320, height: 800 });
  const colors = page.locator('input[type=color]');
  assert.equal(await colors.count(), 2);
  await page.getByLabel('Количество цветов').selectOption('4');
  await colors.nth(3).fill('#123456');
  assert.equal(await page.evaluate(() => patches.at(-1).music_anim_colors[3]), '#123456');
  await page.getByLabel('Количество цветов').selectOption('2');
  assert.equal(await colors.count(), 2);
  for (const [label, key, values] of [
    ['Форма', 'music_shape', ['gradient', 'symmetry', 'alternating', 'rainbow', 'solid']],
    ['Движение', 'music_motion', ['static', 'wave', 'breathe', 'flow', 'flash', 'spectrum']],
  ]) {
    assert.deepEqual(await page.getByLabel(label, { exact: true }).locator('option').evaluateAll(os => os.map(o => o.value)), values);
    for (const value of values) {
      await page.getByLabel(label, { exact: true }).selectOption(value);
      assert.deepEqual(await page.evaluate(() => patches.at(-1)), { [key]: value });
    }
  }
  assert.deepEqual(await page.getByLabel('Движение', { exact: true }).locator('option').allTextContents(),
    ['Без движения', 'Волна', 'Дыхание', 'Течение', 'Пульсация', 'Спектр']);
  await page.getByText('Настройки анимации').click();
  await page.getByLabel('Характер реакции').selectOption('energy');
  for (const [key, max] of Object.entries({ music_speed: 4, music_react: 1, music_sensitivity: 4, music_smooth: 1 })) {
    const slider = page.locator('#orion-' + key);
    await slider.press('Home');
    await slider.press('End');
    assert.deepEqual(await page.evaluate(() => patches.at(-1)), { [key]: max });
  }
  assert.equal(await page.locator('input[type=range]').count(), 5);
  await page.evaluate(() => update({ music_anim_colors: ['#000000', '#ffffff', '#111111'] }));
  assert.equal(await colors.count(), 3);
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
});
test('motion choices and hints describe what the selected shape actually renders', async t => {
  const page = await open(t);
  const shape = page.getByLabel('Форма');
  const motion = page.getByLabel('Движение');
  const spectrum = motion.locator('option[value=spectrum]');
  await motion.selectOption('spectrum');
  await shape.selectOption('alternating');
  assert.ok(await spectrum.isDisabled());
  assert.equal(await motion.inputValue(), 'static');
  await page.evaluate(() => update({ music_motion: 'spectrum' }));
  assert.equal(await motion.inputValue(), 'spectrum', 'an existing preset is not silently rewritten');
  await page.getByText('Для чередования спектр выглядит как режим без движения.').waitFor();
  await shape.selectOption('solid');
  for (const mode of ['flow', 'spectrum']) {
    await motion.selectOption(mode);
    assert.equal(await page.getByText('Используется только первый цвет палитры.').count(), 0);
    await page.getByText('Цвета меняются по всей палитре.').waitFor();
  }
  await motion.selectOption('static');
  await page.getByText('Используется только первый цвет палитры.').waitFor();
});
test('recovery requires consent and excludes global and unrelated settings', async t => {
  const page = await open(t);
  const key = 'orion-panel-editor-v1';
  const stored = { ...settings, music_sync: 'energy', music_speed: 3, brightness: .1, gamma: 2, unrelated: true };
  await page.evaluate(([k, data]) => localStorage.setItem(k, JSON.stringify(data)), [key, stored]);
  await page.reload();
  assert.match(await page.locator('body').innerText(), /Восстановить черновик/);
  await page.evaluate(() => update({ music_speed: 2 }));
  assert.deepEqual(await page.evaluate(() => patches), []);
  await page.getByText('Восстановить черновик').click();
  const expected = Object.fromEntries(Object.entries(stored).filter(([k]) => k.startsWith('music_')));
  assert.deepEqual(await page.evaluate(() => patches), [expected]);
  await page.locator('summary').click();
  await page.locator('#orion-music_speed').press('End');
  assert.deepEqual(await page.evaluate(k => JSON.parse(localStorage.getItem(k)), key), { ...expected, music_speed: 4 });
  await page.reload();
  await page.getByText('Удалить черновик').click();
  assert.equal(await page.evaluate(k => localStorage.getItem(k), key), null);
  assert.deepEqual(await page.evaluate(() => patches), []);
  await page.evaluate(([k, data]) => localStorage.setItem(k, JSON.stringify(data)), [key, { ...stored, music_speed: 100 }]);
  await page.reload();
  assert.equal(await page.getByText('Восстановить черновик').count(), 0);
});
test('reaction controls share limits across modes and keep hints', async t => {
  const page = await open(t);
  await page.evaluate(() => update({ music_sensitivity: 3.141, music_smooth: 0 }));
  await page.getByText('Настройки анимации').click();
  const sync = page.getByLabel('Характер реакции');
  assert.equal(await sync.inputValue(), 'beat');
  const sensitivity = page.locator('#orion-music_sensitivity');
  assert.equal(await sensitivity.inputValue(), '3.141');
  const smooth = page.getByRole('slider', { name: /Сглаживание/ });
  assert.equal(await smooth.inputValue(), '0');
  assert.match(await page.locator('body').innerText(), /Свет плавно горит и ярче вспыхивает на ударах/);
  await sync.selectOption('energy');
  assert.equal(await sensitivity.inputValue(), '3.141');
  assert.equal(await smooth.inputValue(), '0');
  assert.match(await page.locator('body').innerText(), /Свет плавно горит: ярче на громких частях, тише в паузах/);
  assert.match(await page.locator('body').innerText(), /0 — без отклика, 1 — обычный отклик/);
  assert.deepEqual(await page.evaluate(() => patches), [{ music_sync: 'energy' }]);
});
