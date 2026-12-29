// node --test jarvisd/ui/src/routes/speaker/components/dnsPresets.test.js
import { test } from "node:test";
import assert from "node:assert/strict";
import { isIPv4 } from "node:net";
import { DNS_KINDS, DNS_PROVIDERS, bestKind, findPreset, kindOf, kindsFor, presetValue, providerLabel } from "./dnsPresets.js";

const HOST = /^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$/;

test("у каждого готового сервера два своих адреса, имя для DoT и адрес DoH", () => {
  const seenIds = new Set();
  const seenIps = new Set();
  for (const p of DNS_PROVIDERS) {
    assert.ok(!seenIds.has(p.id), p.id);
    seenIds.add(p.id);
    assert.ok(p.title && p.note, p.id);
    // Ядро принимает не больше трёх серверов.
    assert.equal(p.ips.length, 2, p.id);
    for (const ip of p.ips) {
      assert.ok(isIPv4(ip), `${p.id}: ${ip}`);
      assert.ok(!seenIps.has(ip), `${ip} встречается дважды`);
      seenIps.add(ip);
    }
    assert.match(p.tls, HOST, p.id);
    const url = new URL(p.doh);
    assert.equal(url.protocol, "https:", p.id);
    assert.match(url.hostname, HOST, p.id);
    assert.equal(url.pathname, "/dns-query", p.id);
    assert.equal(url.search + url.hash + url.port, "", p.id);
  }
});

test("строка настройки собирается в том виде, в каком её хранит колонка", () => {
  assert.equal(presetValue("cloudflare", "plain"), "1.1.1.1, 1.0.0.1");
  assert.equal(presetValue("google", "dot"), "tls://8.8.8.8#dns.google, tls://8.8.4.4#dns.google");
  assert.equal(
    presetValue("quad9", "doh"),
    "https://dns.quad9.net/dns-query#9.9.9.9, https://dns.quad9.net/dns-query#149.112.112.112",
  );
  assert.equal(presetValue("нет-такого", "plain"), "");
});

test("по сохранённой строке находится сервер и вид, своя строка остаётся своей", () => {
  for (const p of DNS_PROVIDERS) {
    for (const k of DNS_KINDS) {
      assert.deepEqual(findPreset(presetValue(p.id, k.id)), { provider: p.id, kind: k.id }, `${p.id} ${k.id}`);
    }
  }
  // Порядок, регистр и разделители не мешают.
  assert.deepEqual(findPreset("1.0.0.1 1.1.1.1"), { provider: "cloudflare", kind: "plain" });
  assert.deepEqual(findPreset("TLS://8.8.4.4#DNS.Google,tls://8.8.8.8#dns.google"), { provider: "google", kind: "dot" });
  assert.equal(findPreset(""), null);
  assert.equal(findPreset("1.1.1.1"), null, "один адрес из двух — уже своя настройка");
  assert.equal(findPreset("1.1.1.1, 8.8.8.8"), null);
  assert.equal(findPreset("192.168.1.1"), null);
});

test("вид серверов читается из строки", () => {
  assert.equal(kindOf("1.1.1.1, 8.8.8.8"), "plain");
  assert.equal(kindOf("tls://1.1.1.1#cloudflare-dns.com"), "dot");
  assert.equal(kindOf("https://dns.google/dns-query"), "doh");
  assert.equal(kindOf(""), null);
  assert.equal(kindOf("1.1.1.1, tls://1.1.1.1#cloudflare-dns.com"), null);
});

test("предлагаются только те виды, что умеет колонка", () => {
  assert.deepEqual(kindsFor({ dot: true, doh: true }).map((k) => k.id), ["plain", "dot", "doh"]);
  assert.deepEqual(kindsFor({ dot: false, doh: true }).map((k) => k.id), ["plain", "doh"]);
  assert.deepEqual(kindsFor({}).map((k) => k.id), ["plain"]);
  assert.deepEqual(kindsFor(null).map((k) => k.id), ["plain"]);
  assert.equal(bestKind({ dot: true, doh: true }), "dot");
  assert.equal(bestKind({ dot: false, doh: true }), "plain");
});

test("в списке сразу видно, чем сервер отличается", () => {
  assert.equal(providerLabel(DNS_PROVIDERS.find((p) => p.id === "google")), "Google");
  assert.equal(providerLabel(DNS_PROVIDERS.find((p) => p.id === "adguard")), "AdGuard — без рекламы");
});
