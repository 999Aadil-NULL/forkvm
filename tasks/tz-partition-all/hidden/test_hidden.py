from toolz import partition_all


def expected(n, xs):
    return [tuple(xs[i : i + n]) for i in range(0, len(xs), n)]


def test_sequences_iterators_and_strings():
    for n in range(1, 7):
        for length in range(0, 20):
            xs = list(range(length))
            assert list(partition_all(n, xs)) == expected(n, xs)
            assert list(partition_all(n, tuple(xs))) == expected(n, xs)
            assert list(partition_all(n, iter(xs))) == expected(n, xs)
            s = "abcdefghijklmnopqrstuvwxyz"[:length]
            assert list(partition_all(n, s)) == expected(n, list(s))


def test_none_values_are_kept():
    assert list(partition_all(2, [None, None, None])) == [(None, None), (None,)]
