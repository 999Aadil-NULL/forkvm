from unittest import TestCase

from more_itertools import chunked


class ChunkedStrictHidden(TestCase):
    def collect(self, it, n):
        seen = []
        try:
            for c in chunked(it, n, strict=True):
                seen.append(c)
        except ValueError:
            return seen, True
        return seen, False

    def test_lists_and_iterators(self):
        for n in range(1, 6):
            for length in range(0, 13):
                for src in (list(range(length)), iter(range(length))):
                    seen, raised = self.collect(src, n)
                    full = length // n
                    self.assertEqual(raised, length % n != 0)
                    self.assertEqual(seen, [list(range(i * n, i * n + n)) for i in range(full)])

    def test_non_strict_unchanged(self):
        self.assertEqual(list(chunked(range(5), 2)), [[0, 1], [2, 3], [4]])

    def test_n_none_strict(self):
        with self.assertRaises(ValueError):
            list(chunked([1], None, strict=True))
