"""``python -m bonsai`` — the same entry point the ``bonsai`` script uses."""

import sys

from .cli import main

if __name__ == "__main__":
    sys.exit(main())
