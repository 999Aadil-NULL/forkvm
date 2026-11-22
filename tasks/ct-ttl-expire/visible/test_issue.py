import unittest

from cachetools import TTLCache


class TTLBoundaryIssue(unittest.TestCase):
    def test_item_gone_at_expiry(self):
        now = [0]
        c = TTLCache(maxsize=10, ttl=5, timer=lambda: now[0])
        c["a"] = 1
        now[0] = 5
        self.assertNotIn("a", c)
        self.assertIsNone(c.get("a"))

    def test_item_live_before_expiry(self):
        now = [0]
        c = TTLCache(maxsize=10, ttl=5, timer=lambda: now[0])
        c["a"] = 1
        now[0] = 4
        self.assertEqual(c["a"], 1)
