"""Run: python3 -m unittest tools/test_slowkey3_judge0.py (from the repo root)."""
import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import slowkey3_judge0  # noqa: E402


class Judge0(unittest.TestCase):
    def test_self_test(self):
        slowkey3_judge0.self_test()


if __name__ == "__main__":
    unittest.main()
