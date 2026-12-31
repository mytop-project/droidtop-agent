"""The computer's droidtop agent, loadable from Python.

The agent itself is the extension module beside this file; this package only puts its names here. The wheel
also carries the shared library libonii-windowcast the module links (mytop-project/tracker#1035, 7.3) beside
it: Linux and macOS find it through the module's rpath, Windows in the module's own folder.
"""

import os as _os
import sys as _sys

if _sys.platform == "win32":
    _dll_dir = _os.add_dll_directory(_os.path.dirname(_os.path.abspath(__file__)))

from .droidtop_agent import *  # noqa: E402,F401,F403
from .droidtop_agent import __version__  # noqa: E402,F401
