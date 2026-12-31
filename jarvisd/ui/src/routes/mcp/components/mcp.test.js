import assert from "node:assert/strict";
import { test } from "node:test";
import { about, all, status, toggled } from "./mcp.js";

const tool = (name, on = false, description = "") => ({ name, on, description });
const server = (over = {}) => ({ enabled: true, checked: true, error: "", tools: [tool("a", true), tool("b")], ...over });

test("status says what the owner should do next", () => {
  assert.equal(status(server()), "Включено 1 из 2 инструментов");
  assert.equal(status(server({ tools: [tool("a")] })), "Есть 1 инструмент, включите нужные");
  assert.equal(status(server({ enabled: false })), "Выключен: ИИ его инструментов не видит");
  assert.match(status(server({ error: "сервер не ответил вовремя" })), /^Нет связи: сервер не ответил вовремя\. Ниже/);
  assert.equal(status(server({ tools: [], checked: false })), "Ещё не проверен");
  assert.match(status(server({ has_url: false, error: "адрес" })), /^Адрес и токен не сохранились/);
});

test("switches change only their own tool", () => {
  assert.deepEqual(toggled(server(), "b", true), ["a", "b"]);
  assert.deepEqual(toggled(server(), "a", false), []);
  assert.deepEqual(toggled(server(), "a", true), ["a"]);
});

test("all tools fit into the common limit", () => {
  assert.deepEqual(all(server(), true, 10), ["a", "b"]);
  assert.deepEqual(all(server(), true, 0), ["a"]);
  assert.deepEqual(all(server(), false, 10), []);
});

test("long descriptions are cut", () => {
  assert.equal(about(tool("a", false, "  Погода ")), "Погода");
  assert.equal(about(tool("a", false, "я".repeat(300))).length, 221);
});
