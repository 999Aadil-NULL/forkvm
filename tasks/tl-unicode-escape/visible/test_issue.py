import unittest

import tomli


class UnicodeEscapeIssue(unittest.TestCase):
    def test_long_escape(self):
        self.assertEqual(tomli.loads('s = "smile \\U0001F600!"'), {"s": "smile \U0001f600!"})

    def test_short_escape(self):
        self.assertEqual(tomli.loads('s = "caf\\u00E9"'), {"s": "café"})
