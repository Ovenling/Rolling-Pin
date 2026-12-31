"""Check the generated, parser-validated Mango rules and user configuration."""
import re
import sys
from pathlib import Path

config = Path(sys.argv[1]).read_text()
assert "# existing Mango configuration" in config
assert "animations=1" in config
rules = [line for line in config.splitlines() if line.startswith("layerrule=")]
assert len(rules) == 2, rules
expected = {"^ing[.]ovenl[.]rolling_pin[.]pin$", "^ing[.]ovenl[.]rolling_pin[.]pin_menu$"}
for rule in rules:
    parts = rule.removeprefix("layerrule=").split(",")
    assert len(parts) == 4, rule
    assert set(parts[:3]) == {"noanim:1", "noblur:1", "noshadow:1"}, rule
    namespace = parts[3].removeprefix("layer_name:")
    assert namespace in expected, rule
    expected.remove(namespace)
    for unrelated in [
        "ing.ovenl.rolling_pin.pin_extra",
        "ing.ovenl.rolling_pin.pin_menu_extra",
        "ingXovenlXrolling_pinXpin",
        "ingXovenlXrolling_pinXpin_menu",
        "cookie-cutter-pin",
        "pantry",
    ]:
        assert re.search(namespace, unrelated) is None, (namespace, unrelated)
assert not expected
