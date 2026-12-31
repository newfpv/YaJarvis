// Готовые DNS-серверы для раздела «Сеть»: кто, какие адреса и как из них собрать строку настройки.
// Адреса взяты из документации сервисов. Яндекса здесь нет: его серверы колонка берёт сама в режиме «Автоматически».

export const DNS_PROVIDERS = [
  {
    id: "cloudflare",
    title: "Cloudflare",
    note: "Быстрый, ничего не блокирует.",
    ips: ["1.1.1.1", "1.0.0.1"],
    tls: "cloudflare-dns.com",
    doh: "https://cloudflare-dns.com/dns-query",
  },
  {
    id: "google",
    title: "Google",
    note: "Быстрый, ничего не блокирует.",
    ips: ["8.8.8.8", "8.8.4.4"],
    tls: "dns.google",
    doh: "https://dns.google/dns-query",
  },
  {
    id: "quad9",
    title: "Quad9",
    more: "защита от опасных сайтов",
    note: "Не открывает сайты с вирусами и обманом. Рекламу не трогает.",
    ips: ["9.9.9.9", "149.112.112.112"],
    tls: "dns.quad9.net",
    doh: "https://dns.quad9.net/dns-query",
  },
  {
    id: "adguard",
    title: "AdGuard",
    more: "без рекламы",
    note: "Убирает рекламу и счётчики слежки.",
    ips: ["94.140.14.14", "94.140.15.15"],
    tls: "dns.adguard-dns.com",
    doh: "https://dns.adguard-dns.com/dns-query",
  },
  {
    id: "adguard-family",
    title: "AdGuard Семейный",
    more: "без рекламы и сайтов для взрослых",
    note: "Убирает рекламу, сайты для взрослых и включает безопасный поиск.",
    ips: ["94.140.14.15", "94.140.15.16"],
    tls: "family.adguard-dns.com",
    doh: "https://family.adguard-dns.com/dns-query",
  },
  {
    id: "cloudflare-family",
    title: "Cloudflare для семьи",
    more: "без опасных сайтов и сайтов для взрослых",
    note: "Не открывает опасные сайты и сайты для взрослых. Рекламу не трогает.",
    ips: ["1.1.1.3", "1.0.0.3"],
    tls: "family.cloudflare-dns.com",
    doh: "https://family.cloudflare-dns.com/dns-query",
  },
];

// Порядок здесь — порядок в списке «Шифрование DNS».
export const DNS_KINDS = [
  { id: "plain", title: "Без шифрования" },
  { id: "dot", title: "DoT — шифрование TLS" },
  { id: "doh", title: "DoH — шифрование HTTPS" },
];

/** Как сервер называется в списке: «Quad9 — защита от опасных сайтов». */
export function providerLabel(provider) {
  return provider.more ? `${provider.title} — ${provider.more}` : provider.title;
}

function entries(provider, kind) {
  if (kind === "dot") return provider.ips.map((ip) => `tls://${ip}#${provider.tls}`);
  if (kind === "doh") return provider.ips.map((ip) => `${provider.doh}#${ip}`);
  return provider.ips.slice();
}

/** Строка для настройки «Свои DNS-серверы» в том виде, в каком её хранит колонка. */
export function presetValue(providerId, kind) {
  const provider = DNS_PROVIDERS.find((p) => p.id === providerId);
  return provider ? entries(provider, kind).join(", ") : "";
}

function words(text) {
  return String(text || "").toLowerCase().split(/[\s,]+/).filter(Boolean);
}

/** Вид серверов в строке: plain, dot или doh. Пустая или смешанная строка — null. */
export function kindOf(text) {
  const kinds = new Set(words(text).map((w) => (w.startsWith("tls://") ? "dot" : w.startsWith("https://") ? "doh" : "plain")));
  return kinds.size === 1 ? [...kinds][0] : null;
}

/** Какому готовому серверу отвечает строка настройки. Порядок адресов не важен, своя строка — null. */
export function findPreset(text) {
  const have = words(text).sort().join(" ");
  if (!have) return null;
  for (const provider of DNS_PROVIDERS) {
    for (const { id: kind } of DNS_KINDS) {
      if (entries(provider, kind).map((e) => e.toLowerCase()).sort().join(" ") === have) {
        return { provider: provider.id, kind };
      }
    }
  }
  return null;
}

/** Виды, которые умеет эта колонка. Обычный DNS есть всегда, когда DNS вообще меняется. */
export function kindsFor(caps) {
  return DNS_KINDS.filter((k) => k.id === "plain" || (k.id === "dot" && caps?.dot) || (k.id === "doh" && caps?.doh));
}

/** Что предложить, пока человек не выбрал сам: DoT колонка умеет без посредников, поэтому он первый. */
export function bestKind(caps) {
  return caps?.dot ? "dot" : "plain";
}
