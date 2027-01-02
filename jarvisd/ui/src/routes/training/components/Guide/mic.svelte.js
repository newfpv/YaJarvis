// Микрофон выключен кнопкой на колонке. Панель узнаёт об этом из общего опроса, но страницам не сообщает.
import { S } from "#state/panelState.js";

const muted = () => Boolean(S?.speaker?.muted);

export function micSwitch() {
  let off = $state(muted());
  $effect(() => {
    const timer = setInterval(() => { off = muted(); }, 1000);
    return () => clearInterval(timer);
  });
  return { get off() { return off; } };
}
