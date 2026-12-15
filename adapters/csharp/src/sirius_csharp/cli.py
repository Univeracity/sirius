"""CLI entry point for the first-party Sirius C# adapter."""

from sirius_python import serve

from .csharp import handle


def main():
    serve(handle)


if __name__ == "__main__":
    main()
