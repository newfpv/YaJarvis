<script>
  // Ползунок строки настроек: справа, значение сразу за ним. Один вид на всех страницах.
  import { jelly } from "#helpers/core.js";

  let { id = undefined, label, min = 0, max = 100, step = 1, snapFromMin = false, value, format = String, disabled = false, oninput = undefined, onchange } = $props();
  let shown = $state(null);
  let control;

  $effect(() => {
    const next = value;
    if (shown === null) control?.set(next);
  });

  function mount(node) {
    control = jelly(node, {
      label, min, max, step, snapFromMin, format, value,
      disabled: () => disabled,
      onInput: (next) => { shown = next; oninput?.(next); },
      async onChange(next) {
        shown = next;
        try { await onchange(next); } finally { shown = null; }
      },
    });
    return { destroy: () => control.destroy() };
  }
</script>

<span class="ctl rng">
  <div {id} use:mount aria-disabled={disabled}></div>
  <b class="val" aria-hidden="true">{format(shown ?? value)}</b>
</span>
