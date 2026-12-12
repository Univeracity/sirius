"""First-party Python adapter and shared sandbox/LSP primitives for Sirius."""

import json
import sys

__version__ = "0.4.1"


def serve(handler):
    for line in sys.stdin:
        if not line.strip():
            continue
        try:
            response = handler(json.loads(line))
        except Exception as error:  # noqa: BLE001 - preserve the wire response on handler failures
            response = {"ok": False, "message": str(error) or type(error).__name__}
        print(json.dumps(response), flush=True)
