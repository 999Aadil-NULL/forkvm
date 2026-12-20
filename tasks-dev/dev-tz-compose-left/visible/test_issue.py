from toolz import compose, compose_left


def inc(i):
    return i + 1


def double(i):
    return i * 2


def test_compose_left_order():
    assert compose_left(inc, double)(3) == 8


def test_compose_left_is_reversed_compose():
    assert compose_left(inc, double, str)(3) == compose(str, double, inc)(3) == "8"
