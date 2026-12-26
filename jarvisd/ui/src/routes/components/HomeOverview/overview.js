import { androidPanel } from "#helpers/platform.js";
function formatUptime(seconds) {
  const days = Math.floor(seconds / 86400);
  const hours = Math.floor(seconds % 86400 / 3600);
  const minutes = Math.floor(seconds % 3600 / 60);
  if (days) return `${days} д ${hours} ч`;
  if (hours) return `${hours} ч ${minutes} мин`;
  return `${minutes} мин`;
}

function setupSteps({ keys, chatgpt, profiles, active, text_plugins, settings }) {
  const profile = profiles.find((item) => item.id === active);
  const hasTextPlugin = (text_plugins || []).some(({ id }) => profile?.llm_engine === id || profile?.llm_plugin === id);
  return [
    {
      done: Boolean(keys.openai || keys.gemini || keys.grok || chatgpt.signed_in || hasTextPlugin),
      title: "Подключить модель", text: "Выберите готовый сервис или установите свой текстовый плагин", href: "/connections",
    },
    {
      done: Boolean(keys.yandex || settings.home_via !== "jarvis"),
      title: "Умный дом", text: "Через Алису работает сразу; для режима «Джарвис» нужен токен Яндекса", href: "/speaker#system",
    },
    { done: Boolean(settings.city), title: "Ваш город", text: "Для погоды и новостей без уточнений", href: "/speaker#system" },
  ];
}

export function readOverview(state) {
  const { speaker, sys = {} } = state;
  const title = androidPanel ? "Android" : speaker.model || "Яндекс Станция";
  const uptime = sys.uptime_s ? ` · в работе ${formatUptime(sys.uptime_s)}` : "";
  return {
    summary: title + uptime,
    micOnline: speaker.mic, micMuted: speaker.muted,
    steps: setupSteps(state),
  };
}
