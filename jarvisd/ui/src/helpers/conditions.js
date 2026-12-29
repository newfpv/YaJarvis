// Conditions are validated by the host. A malformed remote rule never executes.
function matches(rules, draft) {
  return Array.isArray(rules) && rules.length <= 3 && rules.every((r) =>
    r && typeof r.key === "string" && Object.hasOwn(draft, r.key) &&
    Array.isArray(r.one_of) && r.one_of.includes(String(draft[r.key])));
}
export const shownFor = (field, draft) => !field.visible_if || matches(field.visible_if, draft);
export const neededFor = (field, draft) => field.required ||
  Boolean(field.required_if?.length && matches(field.required_if, draft));
