export function realtimeDraft(catalogue, modelId = catalogue.model, prior = {}) {
  const model = catalogue.models.find(m => m.id === modelId);
  const voices = catalogue.voices[model?.voices];
  const compatible = voices?.items.some(item => item.id === prior.voice);
  return {
    live_model: modelId,
    voice: compatible ? prior.voice : voices?.selected ?? "",
    web_search: model?.web_search ? prior.web_search ?? catalogue.search[modelId] : false,
    realtime_options: Object.fromEntries((model?.fields || []).map(key =>
      [key, prior.realtime_options?.[key] ?? catalogue.defaults[key]])),
  };
}
