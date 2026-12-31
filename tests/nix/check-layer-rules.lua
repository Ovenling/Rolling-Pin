local rules = {}
hl = { layer_rule = function(rule) table.insert(rules, rule) end }
dofile(arg[1])
assert(rolling_pin_user_config == true, "existing user configuration must execute")
assert(#rules == 2, "exactly two Rolling Pin layer rules expected")
local expected = { ["^ing[.]ovenl[.]rolling_pin[.]pin$"] = true, ["^ing[.]ovenl[.]rolling_pin[.]pin_menu$"] = true }
local names = {}
for _, rule in ipairs(rules) do
  assert(expected[rule.match.namespace], "unexpected or duplicate namespace")
  expected[rule.match.namespace] = nil
  assert(rule.no_anim == true, "layer animation must be disabled")
  for key in pairs(rule) do
    assert(key == "name" or key == "match" or key == "no_anim", "unexpected rule action")
  end
  for key in pairs(rule.match) do assert(key == "namespace", "unexpected rule match") end
  assert(type(rule.name) == "string" and not names[rule.name], "unique rule name required")
  names[rule.name] = true
end
