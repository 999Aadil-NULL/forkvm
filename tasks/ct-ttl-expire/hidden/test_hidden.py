import unittest

from cachetools import TTLCache


class TTLBoundaryHidden(unittest.TestCase):
    def test_contains_getitem_get_expire_agree(self):
        for t in (4, 5, 6):
            now = [0]
            c = TTLCache(maxsize=10, ttl=5, timer=lambda now=now: now[0])
            c["a"] = 1
            now[0] = t
            live = t < 5
            self.assertEqual("a" in c, live, t)
            self.assertEqual(c.get("a"), 1 if live else None, t)
            if live:
                self.assertEqual(c["a"], 1)
            else:
                with self.assertRaises(KeyError):
                    c["a"]
            self.assertEqual(len(c), 1 if live else 0, t)

    def test_float_timer_boundary(self):
        now = [10.5]
        c = TTLCache(maxsize=2, ttl=0.25, timer=lambda: now[0])
        c["k"] = "v"
        now[0] = 10.75
        self.assertNotIn("k", c)
        self.assertEqual(list(c.items()), [])
