import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import test from "node:test";
import { haHost, haPackage, haSecretName, haSlug } from "./haPackage.js";

const root = fileURLToPath(new URL("../../../../", import.meta.url));
const read = (path) => readFileSync(root + path, "utf8").replace(/\r\n/g, "\n");

test("пример в docs совпадает с тем, что выдаёт панель", () => {
  const example = read("docs/examples/home-assistant/yajarvis_zal.yaml");
  assert.equal(haPackage({ host: "192.168.1.50:8080", room: "Зал" }), example);
});

test("токена в пакете нет, только ссылка на secrets.yaml", () => {
  const yaml = haPackage({ host: "192.168.1.50:8080", room: "Зал" });
  const auth = yaml.split("\n").filter((line) => line.includes("Authorization"));
  assert.equal(auth.length, 4);
  for (const line of auth) assert.equal(line.trim(), "Authorization: !secret yajarvis_zal_auth");
  const code = yaml.split("\n").filter((line) => !line.startsWith("#"));
  assert.ok(!code.some((line) => line.includes("Bearer")));
  assert.equal(haSecretName("zal"), "yajarvis_zal_auth");
});

test("id сущностей из комнаты: латиница, без шаблонов HA", () => {
  assert.equal(haSlug("Зал"), "zal");
  assert.equal(haSlug("Детская"), "detskaia");
  assert.equal(haSlug("Кухня 2"), "kukhnia_2");
  assert.equal(haSlug("  "), "kolonka");
  assert.equal(haSlug(undefined), "kolonka");
  assert.equal(haSlug("{{ states }}"), "states");
  assert.match(haSlug("очень длинное название комнаты на втором этаже"), /^[a-z0-9_]{1,32}$/);
  const yaml = haPackage({ host: "10.0.0.5", room: "{{ 7*7 }}%" });
  assert.ok(!yaml.includes("{{ 7"));
  assert.ok(!yaml.includes("%\""));
  assert.match(yaml, /^ {6}- name: "YaJarvis 7\*7: громкость"$/m);
  assert.match(haPackage({ host: "10.0.0.5" }), /config\/packages\/yajarvis_kolonka_5\.yaml/);
});

test("адрес: порт и https попадают в каждый запрос", () => {
  const yaml = haPackage({ host: "192.168.1.50:8088", https: true, room: "Зал" });
  const urls = [...yaml.matchAll(/(?:resource|url): (\S+)/g)].map((m) => m[1]);
  assert.deepEqual(urls, [
    "https://192.168.1.50:8088/api/ha/status",
    "https://192.168.1.50:8088/api/ha/announce",
    "https://192.168.1.50:8088/api/ha/ask",
    "https://192.168.1.50:8088/api/ha/action",
  ]);
  assert.equal(yaml.match(/^ {4}verify_ssl: false$/gm).length, 4);
  assert.ok(!haPackage({ host: "192.168.1.50:8080" }).includes("verify_ssl"));
});

test("неверный адрес не даёт пакета", () => {
  for (const bad of ["", "http://1.2.3.4", "1.2.3.4/x", "a b", "host:port", "1.2.3.4:8080\nrest:"]) {
    assert.equal(haHost(bad), "", bad);
    assert.equal(haPackage({ host: bad }), "", bad);
  }
  assert.equal(haHost(" jarvis.local:8080 "), "jarvis.local:8080");
  assert.equal(haHost("[fe80::1]:8080"), "[fe80::1]:8080");
});

test("пакет зовёт только то, что есть в мосте ядра", () => {
  const yaml = haPackage({ host: "192.168.1.50:8080", room: "Зал" });
  const routes = read("jarvis/core/src/web/mod.rs");
  for (const [, path] of yaml.matchAll(/(?:resource|url): https?:\/\/[^/]+(\/\S+)/g)) {
    assert.ok(routes.includes(`.route("${path}"`), path);
  }
  const bridge = read("jarvis/core/src/web/ha_bridge.rs");
  const action = bridge.slice(bridge.indexOf("pub async fn action("), bridge.indexOf("fn valid_phrase_id("));
  const actions = [...yaml.matchAll(/^ {16}action: ([a-z_]+)$/gm)].map((m) => m[1]);
  assert.deepEqual([...new Set(actions)].sort(), ["music", "mute", "stop", "talk", "timer", "volume", "wake"]);
  for (const name of actions) assert.ok(action.includes(`"${name}" =>`), name);
  for (const [, op] of yaml.matchAll(/^ {16}op: ([a-z_]+)$/gm)) assert.ok(action.includes(`"${op}"`), op);
  for (const field of ["level", "muted", "enabled", "op"]) assert.ok(action.includes(`v["${field}"]`), field);
  const status = bridge.slice(bridge.indexOf("pub async fn status("), bridge.indexOf("pub async fn announce("));
  for (const [, key] of yaml.matchAll(/^ {10}- ([a-z_]+)$/gm)) assert.ok(status.includes(`"${key}":`), key);
  for (const [, key] of yaml.matchAll(/state_attr\('sensor\.yajarvis_zal', '([a-z_]+)'\)/g)) {
    assert.match(yaml, new RegExp(`^ {10}- ${key}$`, "m"), key);
  }
});

test("последние фразы разговора в Home Assistant не уходят", () => {
  const yaml = haPackage({ host: "192.168.1.50:8080", room: "Зал" });
  assert.ok(!yaml.includes("last_user_text"));
  assert.ok(!yaml.includes("last_jarvis_answer"));
});

test("разметка YAML ровная, и все команды объявлены", () => {
  const yaml = haPackage({ host: "192.168.1.50:8080", room: "Детская" });
  for (const line of yaml.split("\n")) {
    assert.ok(!line.includes("\t"), line);
    assert.equal((line.match(/^ */)[0].length) % 2, 0, line);
  }
  const defined = new Set([...yaml.matchAll(/^ {2}(yajarvis_[a-z0-9_]+):$/gm)].map((m) => m[1]));
  const called = new Set([...yaml.matchAll(/action: rest_command\.([a-z0-9_]+)$/gm)].map((m) => m[1]));
  assert.deepEqual([...called].sort(), ["yajarvis_detskaia_action", "yajarvis_detskaia_announce"]);
  for (const name of called) assert.ok(defined.has(name), name);
  assert.match(yaml, /^ {6}- name: "YaJarvis detskaia"$/m);
  const ids = [...yaml.matchAll(/unique_id: (\S+)/g)].map((m) => m[1]);
  assert.equal(new Set(ids).size, ids.length);
});

test("колонки без комнаты получают разные id и секреты по адресу", () => {
  assert.equal(haSlug("", "192.168.1.50:8080"), "kolonka_50");
  assert.equal(haSlug(undefined, "192.168.1.51"), "kolonka_51");
  assert.equal(haSlug(" ", "Jarvis-Zal.local:8080"), "kolonka_jarvis_zal");
  assert.equal(haSlug("", "[fe80::1a2b]:8080"), "kolonka_1a2b");
  assert.equal(haSlug("", "плохой адрес"), "kolonka");
  assert.equal(haSlug("Зал", "192.168.1.50:8080"), "zal");
  const a = haPackage({ host: "192.168.1.50:8080" });
  const b = haPackage({ host: "192.168.1.51:8080" });
  const keys = (yaml) => new Set([
    ...[...yaml.matchAll(/^ {2}(yajarvis_[a-z0-9_]+):$/gm)].map((m) => m[1]),
    ...[...yaml.matchAll(/unique_id: (\S+)/g)].map((m) => m[1]),
    ...[...yaml.matchAll(/!secret (\S+)/g)].map((m) => m[1]),
  ]);
  const ka = keys(a);
  const kb = keys(b);
  // И названия в Home Assistant разные: иначе ползунок громкости не той колонки не отличить.
  const names = (yaml) => [...yaml.matchAll(/name: "([^"]+)"/g)].map((m) => m[1]);
  // Датчик состояния назван по id (от имени зависит его entity_id), остальные — по-человечески.
  const shown = (yaml) => names(yaml).filter((n) => n.includes(":"));
  assert.ok(shown(a).length > 3 && shown(a).every((n) => n.startsWith("YaJarvis Колонка 50:")), names(a).join(" | "));
  assert.ok(shown(b).every((n) => n.startsWith("YaJarvis Колонка 51:")));
  assert.ok(names(a).includes("YaJarvis kolonka_50") && names(b).includes("YaJarvis kolonka_51"));
  assert.ok(haPackage({ host: "192.168.1.50:8080", room: "Зал" }).includes("YaJarvis Зал"));
  assert.ok(ka.size > 10);
  for (const k of ka) assert.ok(!kb.has(k), k);
  assert.match(a, /!secret yajarvis_kolonka_50_auth$/m);
  assert.match(b, /!secret yajarvis_kolonka_51_auth$/m);
  assert.match(a, /^ {6}- name: "YaJarvis kolonka_50"$/m);
});

test("кнопка «Скопировать» работает и на http: через copyText", () => {
  const svelte = read("jarvisd/ui/src/components/ServiceEditor/HaPackage.svelte");
  assert.ok(!svelte.includes("navigator.clipboard"));
  assert.match(svelte, /import \{[^}]*\bcopyText\b[^}]*\} from "#helpers\/core\.js"/);
  assert.match(svelte, /copyText\(yaml\)\.then\(/);
  assert.match(svelte, /Не получилось скопировать/);
  assert.match(svelte, /haSlug\(room, host\)/);
});
