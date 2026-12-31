<script>
  // Векторные превью экранов темы без inline-стилей (совместимо со строгим CSP style-src 'self').
  let { theme, screen = "home", compact = false } = $props();
  const uid = $props.id();

  let p = $derived.by(() => {
    const t = theme || {};
    const v = t.vars || {};
    const pr = t.preview || {};
    const isLight = t.scheme === "light";
    const own = (key, derived, fallback) => v[key] || (derived ? derived : fallback);
    const card = pr.card || v["--card"] || (isLight ? "#ffffff" : "#1b1b22");
    const fg = pr.fg || v["--fg"] || (isLight ? "#14161f" : "#f7f5f4");
    const acc = pr.acc || v["--acc"] || (isLight ? "#e56a1c" : "#ff8c43");
    const mix = (a, share, b) => `color-mix(in srgb, ${a} ${share}%, ${b})`;
    const custom = v["--card"] || v["--fg"];
    // Форма: те же настройки, что в разделе «Форма», в масштабе макета.
    const look = t.style || {};
    const radius = parseInt(v["--radius"], 10);
    const corner = (Number.isFinite(radius) ? radius : 16) * (compact ? 0.32 : 0.56);
    const control = look.controls_radius;
    const fill = look.background_colors || [];
    return {
      r: corner,
      ctl: (usual) => (control === undefined ? usual : Math.min(usual * 1.6, control * 0.7)),
      edge: look.shadow === "glow" ? acc : "",
      bw: (usual) => (look.border === undefined ? usual : look.border * (compact ? 0.6 : 1)),
      op: (look.card_opacity ?? 100) / 100,
      kind: t.has_bg || compact && look.background !== "gradient" ? "" : look.background || "",
      c1: fill[0] || (look.background === "gradient" ? acc : fg),
      c2: fill[1] || "",
      soft: fill[0] ? 1 : look.background === "gradient" ? 0.34 : 0.14,
      angle: (look.background_angle ?? 135) - 90,
      bg0: pr.bg0 || v["--bg0"] || (isLight ? "#eef1f6" : "#121218"),
      bg: v["--bg"] || pr.bg0 || (isLight ? "#f5f7fb" : "#14141a"),
      side: v["--side-bg"] || pr.bg0 || (isLight ? "#f8f9fc" : "#15151a"),
      card,
      raise: own("--raise", custom && mix(fg, 7, card), isLight ? "#e9edf5" : "#25252e"),
      chat: v["--chat-bg"] || v["--bg"] || (isLight ? "#f1f4f9" : "#15151b"),
      line: own("--line", custom && mix(fg, 13, card), isLight ? "#d4dae6" : "#303039"),
      fg,
      fg2: v["--fg2"] || (isLight ? "#4d5364" : "#b0afb9"),
      acc,
      accSoft: own("--acc-soft", v["--acc"] && mix(acc, 20, card), isLight ? "#ffebdc" : "#432d23"),
      ok: v["--ok"] || (isLight ? "#189653" : "#4ccf86"),
      warn: v["--warn"] || "#e2a336",
      bad: v["--bad"] || (isLight ? "#d6362c" : "#ff8a80"),
    };
  });
</script>

{#snippet back(w, h, rx)}
  {#if p.kind === "gradient"}
    <linearGradient id="{uid}-g" gradientTransform="rotate({p.angle} .5 .5)">
      <stop offset="0" stop-color={p.c1} stop-opacity={p.soft} /><stop offset="1" stop-color={p.c2 || p.bg0} />
    </linearGradient>
  {:else if p.kind && p.kind !== "plain"}
    <pattern id="{uid}-g" width="12" height="12" patternUnits="userSpaceOnUse" patternTransform={p.kind === "lines" ? `rotate(${p.angle + 90})` : undefined}>
      {#if p.kind === "dots"}<circle cx="6" cy="6" r="0.9" fill={p.c1} fill-opacity={p.soft} />
      {:else}<path d={p.kind === "grid" ? "M0 0H12M0 0V12" : "M0 0H12"} stroke={p.c1} stroke-opacity={p.soft} stroke-width="1" />{/if}
    </pattern>
  {/if}
  {#if p.kind && p.kind !== "plain"}<rect x="0" y="0" width={w} height={h} {rx} fill="url(#{uid}-g)" />{/if}
{/snippet}

{#if compact}
  <svg class="tp-svg" viewBox="0 0 104 76" aria-hidden="true">
    <rect x="0" y="0" width="104" height="76" rx="10" fill={p.bg0} />
    {@render back(104, 76, 10)}
    <rect x="0" y="0" width="26" height="76" rx="10" fill={p.side} />
    <rect x="13" y="0" width="13" height="76" fill={p.side} />
    <rect x="6" y="10" width="14" height="5" rx="2.5" fill={p.acc} />
    <rect x="6" y="21" width="12" height="3.5" rx="1.75" fill={p.fg} opacity="0.32" />
    <rect x="6" y="29" width="14" height="3.5" rx="1.75" fill={p.fg} opacity="0.22" />
    <rect x="32" y="9" width="65" height="18" rx={p.ctl(5)} fill={p.card} stroke={p.line} stroke-width="0.8" />
    <rect x="38" y="16" width="28" height="4" rx="2" fill={p.fg} opacity="0.8" />
    <circle cx="88" cy="18" r="4.5" fill={p.acc} />
    <rect x="32" y="32" width="38" height="35" rx={p.r} fill={p.card} fill-opacity={p.op} stroke={p.edge || p.line} stroke-width={p.bw(0.8)} />
    <rect x="74" y="32" width="23" height="35" rx={p.ctl(5)} fill={p.card} stroke={p.line} stroke-width="0.8" />
    <rect x="37" y="40" width="24" height="4" rx="2" fill={p.fg} opacity="0.7" />
    <rect x="37" y="48" width="28" height="4" rx="2" fill={p.fg2} opacity="0.45" />
    <rect x="79" y="40" width="13" height="7" rx="3.5" fill={p.acc} />
  </svg>
{:else if screen === "settings"}
  <svg class="tp-svg" viewBox="0 0 480 280" aria-hidden="true">
    <rect x="0" y="0" width="480" height="280" rx="16" fill={p.bg0} />
    {@render back(480, 280, 16)}
    <!-- Модальное окно настроек -->
    <rect x="28" y="18" width="424" height="244" rx="14" fill={p.bg} stroke={p.line} stroke-width="1.2" />
    <rect x="28" y="18" width="116" height="244" rx="14" fill={p.side} />
    <line x1="144" y1="18" x2="144" y2="262" stroke={p.line} stroke-width="1" />
    <!-- Поиск в сайдбаре -->
    <rect x="40" y="32" width="92" height="22" rx={p.ctl(6)} fill={p.card} stroke={p.line} stroke-width="1" />
    <circle cx="51" cy="43" r="3.5" fill="none" stroke={p.fg2} stroke-width="1.4" />
    <rect x="59" y="41" width="44" height="4" rx="2" fill={p.fg2} opacity="0.5" />
    <!-- Пункты меню -->
    <rect x="40" y="68" width="92" height="22" rx="6" fill={p.accSoft} />
    <rect x="50" y="77" width="52" height="4.5" rx="2" fill={p.acc} />
    <rect x="50" y="102" width="60" height="4.5" rx="2" fill={p.fg2} opacity="0.65" />
    <rect x="50" y="122" width="48" height="4.5" rx="2" fill={p.fg2} opacity="0.5" />
    <rect x="50" y="142" width="56" height="4.5" rx="2" fill={p.fg2} opacity="0.5" />
    <rect x="50" y="162" width="44" height="4.5" rx="2" fill={p.fg2} opacity="0.4" />
    <!-- Шапка справа -->
    <line x1="144" y1="54" x2="452" y2="54" stroke={p.line} stroke-width="1" />
    <rect x="162" y="33" width="84" height="7" rx="3.5" fill={p.fg} opacity="0.85" />
    <!-- Группа настроек 1 -->
    <rect x="162" y="68" width="68" height="6" rx="3" fill={p.fg} opacity="0.8" />
    <rect x="162" y="82" width="272" height="92" rx={p.r} fill={p.card} fill-opacity={p.op} stroke={p.edge || p.line} stroke-width={p.bw(1)} />
    <!-- Строка 1: ползунок -->
    <rect x="176" y="98" width="86" height="5" rx="2.5" fill={p.fg} opacity="0.8" />
    <rect x="176" y="108" width="118" height="3.5" rx="1.75" fill={p.fg2} opacity="0.55" />
    <rect x="326" y="100" width="94" height="5" rx="2.5" fill={p.raise} />
    <rect x="326" y="100" width="56" height="5" rx="2.5" fill={p.acc} />
    <circle cx="382" cy="102.5" r="5" fill={p.acc} />
    <line x1="176" y1="126" x2="420" y2="126" stroke={p.line} stroke-width="0.8" />
    <!-- Строка 2: тумблер -->
    <rect x="176" y="142" width="98" height="5" rx="2.5" fill={p.fg} opacity="0.8" />
    <rect x="176" y="152" width="128" height="3.5" rx="1.75" fill={p.fg2} opacity="0.55" />
    <rect x="388" y="141" width="32" height="17" rx="8.5" fill={p.acc} />
    <circle cx="411" cy="149.5" r="6" fill="#ffffff" />
    <!-- Группа 2: select + кнопка -->
    <rect x="162" y="188" width="272" height="58" rx={p.r} fill={p.card} fill-opacity={p.op} stroke={p.edge || p.line} stroke-width={p.bw(1)} />
    <rect x="176" y="206" width="76" height="5" rx="2.5" fill={p.fg} opacity="0.8" />
    <rect x="306" y="199" width="114" height="24" rx="7" fill={p.bg0} stroke={p.line} stroke-width="1" />
    <rect x="316" y="209" width="52" height="4.5" rx="2" fill={p.fg} opacity="0.7" />
    <rect x="176" y="220" width="96" height="3.5" rx="1.75" fill={p.fg2} opacity="0.5" />
  </svg>
{:else if screen === "palette"}
  <svg class="tp-svg" viewBox="0 0 480 280" aria-hidden="true">
    <rect x="0" y="0" width="480" height="280" rx="16" fill={p.bg0} />
    {@render back(480, 280, 16)}
    <!-- Карточки виджетов -->
    <rect x="20" y="20" width="140" height="114" rx={p.r} fill={p.card} fill-opacity={p.op} stroke={p.edge || p.line} stroke-width={p.bw(1.2)} />
    <rect x="34" y="34" width="46" height="5" rx="2.5" fill={p.fg2} opacity="0.7" />
    <rect x="34" y="54" width="88" height="22" rx="5" fill={p.fg} opacity="0.9" />
    <rect x="34" y="86" width="70" height="5" rx="2.5" fill={p.fg2} opacity="0.6" />
    <rect x="34" y="102" width="112" height="18" rx="7" fill={p.raise} />
    <rect x="42" y="109" width="48" height="4.5" rx="2" fill={p.acc} />

    <rect x="172" y="20" width="140" height="114" rx={p.r} fill={p.card} fill-opacity={p.op} stroke={p.edge || p.line} stroke-width={p.bw(1.2)} />
    <rect x="186" y="34" width="58" height="5" rx="2.5" fill={p.fg2} opacity="0.7" />
    <circle cx="212" cy="76" r="18" fill={p.accSoft} />
    <circle cx="212" cy="76" r="10" fill={p.acc} />
    <rect x="240" y="64" width="54" height="10" rx="4" fill={p.fg} opacity="0.85" />
    <rect x="240" y="82" width="42" height="5" rx="2.5" fill={p.fg2} opacity="0.6" />
    <rect x="186" y="106" width="112" height="14" rx="6" fill={p.raise} />

    <rect x="324" y="20" width="136" height="114" rx={p.r} fill={p.card} fill-opacity={p.op} stroke={p.edge || p.line} stroke-width={p.bw(1.2)} />
    <rect x="338" y="34" width="64" height="5" rx="2.5" fill={p.fg2} opacity="0.7" />
    <rect x="338" y="52" width="108" height="20" rx="7" fill={p.accSoft} />
    <rect x="348" y="60" width="52" height="4.5" rx="2" fill={p.acc} />
    <rect x="338" y="78" width="108" height="20" rx="7" fill={p.raise} />
    <rect x="348" y="86" width="66" height="4.5" rx="2" fill={p.fg} opacity="0.7" />
    <rect x="338" y="104" width="108" height="18" rx="7" fill={p.raise} />

    <!-- Палитра цветов -->
    <rect x="20" y="148" width="440" height="112" rx={p.r} fill={p.card} fill-opacity={p.op} stroke={p.edge || p.line} stroke-width={p.bw(1.2)} />
    <rect x="36" y="164" width="104" height="6" rx="3" fill={p.fg} opacity="0.85" />
    <rect x="36" y="182" width="58" height="44" rx="10" fill={p.bg0} stroke={p.line} stroke-width="1" />
    <rect x="104" y="182" width="58" height="44" rx="10" fill={p.side} stroke={p.line} stroke-width="1" />
    <rect x="172" y="182" width="58" height="44" rx="10" fill={p.raise} stroke={p.line} stroke-width="1" />
    <rect x="240" y="182" width="58" height="44" rx="10" fill={p.acc} />
    <rect x="308" y="182" width="44" height="44" rx="10" fill={p.ok} />
    <rect x="362" y="182" width="44" height="44" rx="10" fill={p.warn} />
    <rect x="416" y="182" width="30" height="44" rx="10" fill={p.bad} />
    <rect x="36" y="236" width="140" height="5" rx="2.5" fill={p.fg2} opacity="0.65" />
    <rect x="348" y="232" width="98" height="16" rx="8" fill={p.acc} />
  </svg>
{:else}
  <!-- Главная страница -->
  <svg class="tp-svg" viewBox="0 0 480 280" aria-hidden="true">
    <rect x="0" y="0" width="480" height="280" rx="16" fill={p.bg0} />
    {@render back(480, 280, 16)}
    <!-- Боковое меню -->
    <rect x="0" y="0" width="96" height="280" rx="16" fill={p.side} />
    <rect x="48" y="0" width="48" height="280" fill={p.side} />
    <line x1="96" y1="0" x2="96" y2="280" stroke={p.line} stroke-width="1" />
    <circle cx="24" cy="28" r="10" fill={p.accSoft} />
    <circle cx="24" cy="28" r="5" fill="none" stroke={p.acc} stroke-width="2.2" />
    <rect x="40" y="23" width="42" height="5.5" rx="2.5" fill={p.fg} opacity="0.9" />
    <rect x="40" y="32" width="32" height="3.5" rx="1.75" fill={p.fg2} opacity="0.55" />
    <rect x="12" y="54" width="72" height="22" rx="7" fill={p.accSoft} />
    <rect x="22" y="63" width="38" height="4.5" rx="2" fill={p.acc} />
    <rect x="22" y="88" width="44" height="4.5" rx="2" fill={p.fg2} opacity="0.6" />
    <rect x="22" y="108" width="36" height="4.5" rx="2" fill={p.fg2} opacity="0.5" />
    <rect x="22" y="128" width="48" height="4.5" rx="2" fill={p.fg2} opacity="0.45" />
    <rect x="22" y="148" width="40" height="4.5" rx="2" fill={p.fg2} opacity="0.4" />
    <!-- Шапка главной -->
    <rect x="112" y="18" width="78" height="10" rx="5" fill={p.fg} opacity="0.9" />
    <rect x="112" y="33" width="110" height="4" rx="2" fill={p.fg2} opacity="0.55" />
    <rect x="378" y="18" width="84" height="22" rx={p.ctl(8)} fill={p.card} stroke={p.line} stroke-width="1" />
    <circle cx="390" cy="29" r="3.5" fill={p.ok} />
    <rect x="399" y="27" width="52" height="4.5" rx="2" fill={p.fg} opacity="0.75" />
    <!-- Метрики KPI -->
    <rect x="112" y="50" width="82" height="42" rx={p.r} fill={p.card} fill-opacity={p.op} stroke={p.edge || p.line} stroke-width={p.bw(1)} />
    <rect x="122" y="59" width="36" height="4" rx="2" fill={p.fg2} opacity="0.6" />
    <rect x="122" y="70" width="30" height="9" rx="3" fill={p.fg} opacity="0.9" />
    <path d="M114 86 Q134 78 154 83 T192 77" fill="none" stroke={p.acc} stroke-width="1.6" />
    <rect x="202" y="50" width="82" height="42" rx={p.r} fill={p.card} fill-opacity={p.op} stroke={p.edge || p.line} stroke-width={p.bw(1)} />
    <rect x="212" y="59" width="32" height="4" rx="2" fill={p.fg2} opacity="0.6" />
    <rect x="212" y="70" width="38" height="9" rx="3" fill={p.fg} opacity="0.9" />
    <path d="M204 85 Q224 81 244 84 T282 79" fill="none" stroke={p.acc} stroke-width="1.6" />
    <rect x="292" y="50" width="82" height="42" rx={p.r} fill={p.card} fill-opacity={p.op} stroke={p.edge || p.line} stroke-width={p.bw(1)} />
    <rect x="302" y="59" width="40" height="4" rx="2" fill={p.fg2} opacity="0.6" />
    <rect x="302" y="70" width="28" height="9" rx="3" fill={p.fg} opacity="0.9" />
    <rect x="382" y="50" width="80" height="42" rx={p.r} fill={p.card} fill-opacity={p.op} stroke={p.edge || p.line} stroke-width={p.bw(1)} />
    <rect x="392" y="59" width="30" height="4" rx="2" fill={p.fg2} opacity="0.6" />
    <rect x="392" y="70" width="34" height="9" rx="3" fill={p.fg} opacity="0.9" />
    <!-- Чат -->
    <rect x="112" y="102" width="214" height="162" rx={p.r} fill={p.card} fill-opacity={p.op} stroke={p.edge || p.line} stroke-width={p.bw(1)} />
    <rect x="113" y="128" width="212" height="104" fill={p.chat} />
    <circle cx="128" cy="115" r="7" fill={p.accSoft} />
    <rect x="140" y="112" width="54" height="5.5" rx="2.5" fill={p.fg} opacity="0.85" />
    <rect x="192" y="142" width="118" height="24" rx="10" fill={p.accSoft} />
    <rect x="204" y="151" width="88" height="5" rx="2.5" fill={p.fg} opacity="0.85" />
    <rect x="124" y="176" width="136" height="32" rx="10" fill={p.raise} />
    <rect x="136" y="185" width="96" height="4.5" rx="2" fill={p.fg} opacity="0.8" />
    <rect x="136" y="195" width="72" height="4.5" rx="2" fill={p.fg2} opacity="0.65" />
    <rect x="122" y="239" width="166" height="18" rx="9" fill={p.bg0} stroke={p.line} stroke-width="1" />
    <circle cx="304" cy="248" r="9" fill={p.acc} />
    <!-- Плеер и расписание справа -->
    <rect x="336" y="102" width="126" height="82" rx={p.r} fill={p.card} fill-opacity={p.op} stroke={p.edge || p.line} stroke-width={p.bw(1)} />
    <rect x="348" y="114" width="28" height="28" rx="7" fill={p.raise} />
    <rect x="384" y="118" width="56" height="5.5" rx="2.5" fill={p.fg} opacity="0.85" />
    <rect x="384" y="129" width="42" height="4" rx="2" fill={p.fg2} opacity="0.6" />
    <rect x="348" y="152" width="102" height="18" rx="9" fill={p.bg0} stroke={p.line} stroke-width="1" />
    <circle cx="441" cy="161" r="8" fill={p.acc} />
    <rect x="336" y="194" width="126" height="70" rx={p.r} fill={p.card} fill-opacity={p.op} stroke={p.edge || p.line} stroke-width={p.bw(1)} />
    <rect x="348" y="206" width="58" height="5" rx="2.5" fill={p.fg2} opacity="0.7" />
    <rect x="348" y="222" width="44" height="10" rx="4" fill={p.fg} opacity="0.85" />
    <rect x="424" y="221" width="26" height="13" rx="6.5" fill={p.acc} />
    <circle cx="443" cy="227.5" r="4.5" fill="#ffffff" />
    <rect x="348" y="246" width="102" height="4" rx="2" fill={p.fg2} opacity="0.4" />
  </svg>
{/if}

<style>
  .tp-svg { width: 100%; height: auto; display: block; border-radius: inherit; }
</style>
