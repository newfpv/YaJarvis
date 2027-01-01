// node --test jarvisd/ui/src/state/pluginVolume.test.js
import { test } from "node:test";
import assert from "node:assert/strict";

async function load() {
  return import(`./pluginVolume.js?t=${Date.now()}-${Math.random()}`);
}

function jsonResponse(body, ok = true, status = 200) {
  return { ok, status, json: async () => body };
}

test("refresh получает /api/panel/volume и публикует controls подписчикам", async () => {
  const { pluginVolumeControls, refreshPluginVolume, subscribePluginVolume } = await load();
  const seen = [];
  subscribePluginVolume((list) => seen.push(list));

  globalThis.fetch = async (url, opts) => {
    assert.equal(url, "/api/panel/volume");
    assert.equal(opts.method, "GET");
    return jsonResponse({ controls: [{ plugin: "bt-speakers", id: "group", value: 40 }] });
  };

  await refreshPluginVolume();
  assert.deepEqual(pluginVolumeControls(), [{ plugin: "bt-speakers", id: "group", value: 40 }]);
  // subscriber got immediate call + update
  assert.deepEqual(seen.at(-1), [{ plugin: "bt-speakers", id: "group", value: 40 }]);
});

test("ошибка refresh сохраняет последний список", async () => {
  const { pluginVolumeControls, refreshPluginVolume } = await load();
  globalThis.fetch = async () => jsonResponse({ controls: [{ plugin: "bt-speakers", id: "group", value: 40 }] });
  await refreshPluginVolume();
  assert.deepEqual(pluginVolumeControls(), [{ plugin: "bt-speakers", id: "group", value: 40 }]);

  globalThis.fetch = async () => { throw new Error("offline"); };
  await assert.doesNotReject(() => refreshPluginVolume());
  assert.deepEqual(pluginVolumeControls(), [{ plugin: "bt-speakers", id: "group", value: 40 }]);
});

test("setPluginVolume шлёт POST {plugin,id,value} и применяет возвращённые controls", async () => {
  const { pluginVolumeControls, setPluginVolume } = await load();
  const calls = [];
  globalThis.fetch = async (url, opts) => {
    calls.push({ url, method: opts.method, body: JSON.parse(opts.body) });
    if (opts.method === "POST") {
      return jsonResponse({ controls: [{ plugin: "bt-speakers", id: "group", value: 55 }] });
    }
    // refresh after settle
    return jsonResponse({ controls: [{ plugin: "bt-speakers", id: "group", value: 55 }] });
  };

  await setPluginVolume("bt-speakers", "group", 55);
  const post = calls.find((c) => c.method === "POST");
  assert.deepEqual(post, {
    url: "/api/panel/volume",
    method: "POST",
    body: { plugin: "bt-speakers", id: "group", value: 55 },
  });
  assert.equal(pluginVolumeControls()[0].value, 55);
});

test("подписчики уведомляются и отписываются", async () => {
  const { refreshPluginVolume, subscribePluginVolume } = await load();
  const seen = [];
  const unsub = subscribePluginVolume((list) => seen.push(list.map((x) => x.value)));
  // immediate call with current (empty) state
  assert.deepEqual(seen, [[]]);

  globalThis.fetch = async () => jsonResponse({ controls: [{ plugin: "bt-speakers", id: "group", value: 10 }] });
  await refreshPluginVolume();
  assert.deepEqual(seen, [[], [10]]);

  unsub();
  globalThis.fetch = async () => jsonResponse({ controls: [{ plugin: "bt-speakers", id: "group", value: 20 }] });
  await refreshPluginVolume();
  // no new notification after unsubscribe
  assert.deepEqual(seen, [[], [10]]);
});

test("hasPluginVolumeSubscribers false -> true -> false", async () => {
  const { hasPluginVolumeSubscribers, subscribePluginVolume } = await load();
  assert.equal(hasPluginVolumeSubscribers(), false);
  const unsub = subscribePluginVolume(() => {});
  assert.equal(hasPluginVolumeSubscribers(), true);
  unsub();
  assert.equal(hasPluginVolumeSubscribers(), false);
});

test("refresh single-flight и коалесценция set", async () => {
  const { refreshPluginVolume, setPluginVolume, pluginVolumeControls } = await load();

  // single-flight refresh: 2 parallel refreshes -> 1 fetch
  let refreshCount = 0;
  let resolveRefresh;
  globalThis.fetch = (url, opts) => {
    if (opts.method === "GET") {
      refreshCount++;
      return new Promise((resolve) => { resolveRefresh = resolve; });
    }
    return Promise.resolve(jsonResponse({ controls: [] }));
  };
  const p1 = refreshPluginVolume();
  const p2 = refreshPluginVolume();
  assert.equal(refreshCount, 1);
  resolveRefresh(jsonResponse({ controls: [{ plugin: "bt-speakers", id: "group", value: 1 }] }));
  await Promise.all([p1, p2]);
  assert.equal(refreshCount, 1);

  // coalescing set: two sets in a row before response -> second POST with latest value
  const postValues = [];
  let resolveFirstPost;
  let postCount = 0;
  globalThis.fetch = (url, opts) => {
    if (opts.method === "POST") {
      postCount++;
      const body = JSON.parse(opts.body);
      postValues.push(body.value);
      if (postCount === 1) {
        return new Promise((resolve) => { resolveFirstPost = resolve; });
      }
      return Promise.resolve(jsonResponse({ controls: [{ plugin: "bt-speakers", id: "group", value: body.value }] }));
    }
    // refresh GET
    return Promise.resolve(jsonResponse({ controls: [{ plugin: "bt-speakers", id: "group", value: postValues.at(-1) ?? 1 }] }));
  };

  const s1 = setPluginVolume("bt-speakers", "group", 10);
  const s2 = setPluginVolume("bt-speakers", "group", 20);
  // first POST sent immediately
  assert.equal(postCount, 1);
  assert.deepEqual(postValues, [10]);

  // resolve first POST; coalesced second should fire with latest value
  resolveFirstPost(jsonResponse({ controls: [{ plugin: "bt-speakers", id: "group", value: 10 }] }));
  await s1;
  await s2;
  // allow pending refresh microtasks to settle
  await new Promise((r) => setTimeout(r, 0));

  assert.equal(postCount, 2);
  assert.deepEqual(postValues, [10, 20]);
  assert.equal(pluginVolumeControls()[0].value, 20);
});

test("устаревший GET не перезаписывает controls после POST setPluginVolume", async () => {
  const { refreshPluginVolume, setPluginVolume, pluginVolumeControls } = await load();

  let resolveGetA;
  let getCount = 0;
  const postBodies = [];
  globalThis.fetch = (url, opts) => {
    if (opts.method === "GET") {
      getCount++;
      if (getCount === 1) {
        return new Promise((resolve) => { resolveGetA = resolve; });
      }
      // follow-up GET after stale A must start after A settled
      return Promise.resolve(jsonResponse({ controls: [{ plugin: "bt-speakers", id: "group", value: 60 }] }));
    }
    if (opts.method === "POST") {
      postBodies.push(JSON.parse(opts.body));
      return Promise.resolve(jsonResponse({ controls: [{ plugin: "bt-speakers", id: "group", value: 55 }] }));
    }
    throw new Error("unexpected " + opts.method);
  };

  // start refresh A (in flight)
  const refreshA = refreshPluginVolume();
  assert.equal(getCount, 1);

  // POST applies newer value while A is still in flight
  const setP = setPluginVolume("bt-speakers", "group", 55);
  await new Promise((r) => setTimeout(r, 0));

  assert.deepEqual(postBodies, [{ plugin: "bt-speakers", id: "group", value: 55 }]);
  assert.equal(pluginVolumeControls()[0].value, 55);

  // resolve stale GET A with old value
  resolveGetA(jsonResponse({ controls: [{ plugin: "bt-speakers", id: "group", value: 40 }] }));
  await refreshA;
  await setP;
  await new Promise((r) => setTimeout(r, 0));

  // stale A must not win; follow-up GET happened and its fresh value applies
  assert.ok(getCount >= 2);
  assert.equal(pluginVolumeControls()[0].value, 60);
});
