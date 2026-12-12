"""CLI entry point for the first-party Sirius Python adapter."""

from . import __version__, serve
from .python import impact, reference


def handle(request):
    if request["op"] == "impact":
        return impact(request)
    response = reference["handle"](request)
    if request["op"] == "handshake":
        response["version"] = __version__
        response["capabilities"].append("impact")
    return response


def main():
    serve(handle)


if __name__ == "__main__":
    main()
