#!/usr/bin/env python3
"""Former name of sram_tb.py (kept for run directories that were started with it)."""
import os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from sram_tb import *            # noqa: F401,F403
from sram_tb import main

if __name__ == '__main__':
    main()
