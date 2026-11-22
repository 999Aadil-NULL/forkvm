from unittest import TestCase

from more_itertools import windowed


class WindowedStepIssueTests(TestCase):
    def test_docstring_example(self):
        self.assertEqual(
            list(windowed([1, 2, 3, 4, 5, 6], 3, fillvalue="!", step=2)),
            [(1, 2, 3), (3, 4, 5), (5, 6, "!")],
        )

    def test_step_one(self):
        self.assertEqual(list(windowed([1, 2, 3, 4], 3)), [(1, 2, 3), (2, 3, 4)])
