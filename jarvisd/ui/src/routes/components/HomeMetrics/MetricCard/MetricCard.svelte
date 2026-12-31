<script>
  import { sparkPaths } from "../metrics.js";

  let { metric } = $props();
  let paths = $derived(sparkPaths(metric.series, 160, 46));
  const show = (value) => String(value).replace(".", ",");
</script>

<div class="kpi" id={"k-" + metric.id}>
  <span class="label">{metric.label}</span>
  <div class="value">
    <b>{metric.value == null ? "—" : show(metric.value)}</b>
    {#if metric.value != null}
      <span>{#if metric.total}<span class="detail">из {show(metric.total)}&nbsp;</span>{/if}{metric.unit}</span>
    {/if}
  </div>
  {#if paths}
    <svg class="spark" viewBox="0 0 160 46" preserveAspectRatio="none" aria-hidden="true">
      <path class="a" d={paths.area}></path>
      <path class="l" d={paths.line}></path>
    </svg>
  {/if}
</div>

<style>
  .kpi {container-type:inline-size;overflow:hidden}
  .label {display:block;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;min-width:0}
  .value {min-width:0;overflow:hidden}
  .value span {white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
  @container (max-width: 140px) {
    .detail {display:none}
  }
  @container (max-width: 78px) {
    .spark {display:none}
  }
</style>
