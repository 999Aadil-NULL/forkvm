from toolz import compose, compose_left, identity


def test_orders_and_arities():
    fs = [lambda x: x + 1, lambda x: x * 3, lambda x: x - 2, str]
    for k in range(1, len(fs) + 1):
        chain = fs[:k]
        x = 5
        for f in chain:
            x = f(x)
        assert compose_left(*chain)(5) == x
        assert compose_left(*chain)(5) == compose(*reversed(chain))(5)


def test_multiple_args_go_to_first_function():
    assert compose_left(lambda a, b: a - b, abs)(2, 7) == 5


def test_no_functions_is_identity():
    assert compose_left() is identity
