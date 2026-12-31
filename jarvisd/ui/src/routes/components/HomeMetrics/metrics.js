// CPU is already normalized across all cores. Give CPU and resident RAM equal weight.
function jarvisLoad(point) {
  if (!Number.isFinite(point.me) || !Number.isFinite(point.me_mem_pct)) return null;
  return Math.min(100, Math.max(0, (point.me + point.me_mem_pct) / 2));
}

// Память колонки — от 87 МБ на Мини 2 до нескольких гигабайт на Станции 3.
function storage({ disk_total_mb: total, disk_free_mb: free } = {}, points) {
  const big = total >= 2048;
  const size = (mb) => (big ? Math.round(mb / 102.4) / 10 : mb);
  return {
    id: "disk", label: "Хранилище", value: total && free != null ? size(total - free) : null, unit: big ? "ГБ" : "МБ",
    total: total ? size(total) : null,
    series: points.map((p) => (total && p.disk ? total - p.disk : null)),
  };
}

export function readMetrics(system = {}, points = [], { showStorage = false } = {}) {
  const { temp_c, mem_total_mb, mem_avail_mb, wifi_dbm } = system;
  const used = mem_total_mb && mem_avail_mb != null ? mem_total_mb - mem_avail_mb : null;
  // The very first sample after boot has no CPU delta.
  const deltas = points.slice(1);
  const cpu = deltas.at(-1)?.cpu;
  const loads = deltas.map(jarvisLoad);
  const load = loads.at(-1);
  return [
    {
      id: "temp", label: "Температура", value: temp_c ? Math.round(temp_c) : null, unit: "°C",
      series: points.map((p) => p.temp || null),
    },
    {
      id: "mem", label: "Память", value: used, unit: "МБ", total: mem_total_mb,
      series: points.map((p) => p.mem),
    },
    ...(showStorage ? [storage(system, points)] : []),
    {
      id: "cpu", label: "Процессор", value: cpu == null ? null : Math.round(cpu), unit: "%",
      series: deltas.map((p) => p.cpu),
    },
    {
      id: "jarvis", label: "Джарвис", value: load == null ? null : Math.round(load), unit: "%",
      series: loads,
    },
    {
      id: "wifi", label: "Wi-Fi", value: wifi_dbm || null, unit: "дБм",
      series: points.map((p) => p.wifi || null),
    },
  ];
}

export function sparkPaths(series, width, height) {
  const values = series.filter((value) => value != null && !isNaN(value));
  if (values.length < 2) return null;
  let low = Math.min(...values);
  let high = Math.max(...values);
  if (high - low < 1e-6) {
    low -= 1;
    high += 1;
  }
  const top = height * 0.3;
  const line = values.map((value, index) => {
    const x = index / (values.length - 1) * width;
    const y = top + (1 - (value - low) / (high - low)) * (height - top - 2);
    return `${index ? "L" : "M"}${x.toFixed(2)} ${y.toFixed(2)}`;
  }).join("");
  return { line, area: `${line}L${width} ${height}L0 ${height}Z` };
}
