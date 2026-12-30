-- Файл читается при каждом открытии страницы: поменяли recipes.json, и панель покажет новое.
local function recipes()
  return jarvis.json.read("recipes.json") or {}
end

local function find(list, key, value)
  for _, item in ipairs(list) do
    if item[key] == value then return item end
  end
  return list[1]
end

return {
  -- values — что сейчас стоит в полях, даже если ещё не нажали «Сохранить».
  page_render = function(req)
    local all = recipes()
    local group = find(all, "kind", req.values.kind)
    if not group then return { fields = { kind = { hint = "В recipes.json пока пусто" } } } end
    local dish = find(group.dishes, "id", req.values.dish)
    local people = req.values.people or 1

    local kinds, dishes, items = {}, {}, {}
    for _, g in ipairs(all) do kinds[#kinds + 1] = g.kind end
    for _, d in ipairs(group.dishes) do dishes[#dishes + 1] = { value = d.id, label = d.name } end
    for _, item in ipairs(dish.items) do
      items[#items + 1] = "• " .. item.name .. " " .. item.amount * people .. " " .. item.unit
    end

    return {
      fields = {
        kind = { options = kinds, value = group.kind },
        -- tone красит подсказку, \n переносит строку (0.11.10+).
        dish = { options = dishes, value = dish.id, hint = "Готовится " .. dish.minutes .. " мин", tone = dish.minutes > 30 and "warn" or "ok" },
        people = { hint = "Понадобится:\n" .. table.concat(items, "\n") },
      },
    }
  end,

  command = function(text)
    if text ~= "что приготовить" then return nil end
    local group = find(recipes(), "kind", jarvis.settings.kind)
    local dish = group and find(group.dishes, "id", jarvis.settings.dish)
    return dish and ("Предлагаю: " .. dish.name .. ", " .. dish.minutes .. " минут.") or "Рецептов пока нет."
  end,
}
