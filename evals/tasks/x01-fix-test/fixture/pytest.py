import importlib.util
import sys
from pathlib import Path

paths = [Path(value) for value in sys.argv[1:] if value.endswith(".py")]
for path in paths:
    spec = importlib.util.spec_from_file_location("eval_test_module", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    for name in sorted(dir(module)):
        if name.startswith("test_"):
            getattr(module, name)()
print(f"{len(paths)} test file(s) passed")
