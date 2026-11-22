import unittest

from cachetools import LRUCache


class LRUGetHidden(unittest.TestCase):
    def test_get_refreshes_recency(self):
        c = LRUCache(maxsize=2)
        c["a"], c["b"] = 1, 2
        self.assertEqual(c.get("a"), 1)
        c["c"] = 3
        self.assertEqual(sorted(c), ["a", "c"])

    def test_get_default_and_missing(self):
        c = LRUCache(maxsize=2)
        self.assertIsNone(c.get("x"))
        self.assertEqual(c.get("x", 5), 5)
        c["a"] = 1
        c.get("missing")
        c["b"], c["c"] = 2, 3
        self.assertEqual(sorted(c), ["b", "c"])

    def test_getitem_still_refreshes(self):
        c = LRUCache(maxsize=2)
        c["a"], c["b"] = 1, 2
        c["a"]
        c["c"] = 3
        self.assertEqual(sorted(c), ["a", "c"])
