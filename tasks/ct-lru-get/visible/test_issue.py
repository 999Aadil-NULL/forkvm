import unittest

from cachetools import LRUCache


class LRUGetIssue(unittest.TestCase):
    def test_get_makes_entry_most_recent(self):
        c = LRUCache(maxsize=2)
        c["a"], c["b"] = 1, 2
        self.assertEqual(c.get("a"), 1)
        c["c"] = 3  # evicts the least recently used entry, which is now "b"
        self.assertIn("a", c)
        self.assertNotIn("b", c)
