import assert from "node:assert/strict";
import test from "node:test";
import { segments } from "./richText.js";

test("ссылки http и https становятся ссылками, остальное — текстом", () => {
  assert.deepEqual(segments("Ключ: https://example.com/key?a=1 и всё"), [
    { text: "Ключ: " },
    { text: "https://example.com/key?a=1", href: "https://example.com/key?a=1" },
    { text: " и всё" },
  ]);
  assert.deepEqual(segments("http://192.168.1.5:8080"), [{ text: "http://192.168.1.5:8080", href: "http://192.168.1.5:8080" }]);
  for (const bad of ["javascript:alert(1)", "data:text/html,<b>", "ftp://x.ru", "https://"]) {
    assert.deepEqual(segments(bad), [{ text: bad }]);
  }
});

test("точка и скобка в конце фразы не входят в адрес", () => {
  assert.equal(segments("См. https://a.ru/x.")[1].href, "https://a.ru/x");
  assert.equal(segments("(тут https://a.ru/x)")[1].href, "https://a.ru/x");
  assert.equal(segments("https://ru.wikipedia.org/wiki/A_(b)")[0].href, "https://ru.wikipedia.org/wiki/A_(b)");
  assert.equal(segments("«https://a.ru»!")[1].href, "https://a.ru");
});

test("переносы строк остаются в тексте, пустое не ломается", () => {
  assert.deepEqual(segments("раз\nhttps://a.ru\nдва").map((s) => s.text), ["раз\n", "https://a.ru", "\nдва"]);
  assert.deepEqual(segments(null), []);
  assert.deepEqual(segments(5), [{ text: "5" }]);
});
