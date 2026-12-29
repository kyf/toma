"""Fixed test oracle. Load only the copied arithmetic fixture."""
from runpy import run_path

add = run_path("/tmp/calc.py")["add"]
cases = [(1, 2, 3), (-7, 3, -4), (0, 0, 0), (3, -5, -2)]
for left, right, expected in cases:
    assert add(left, right) == expected
print(len(cases))
