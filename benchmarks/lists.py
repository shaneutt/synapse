"""List tasks. All expected values are literals independent of the programs."""

from .suite import Call, Function, Task, examples

LIST = "List<Int>"
INPUT = (("xs", LIST),)


def _step(name, behavior, result, body, helper=""):
    fn = Function(name, INPUT, result)
    return fn, behavior, helper + fn.synapse_signature + "\n  returns " + body + "\n"


def _fold(name, behavior, result, nil, cons):
    return _step(name, behavior, result, f"match xs\n    when Nil -> {nil}\n    when Cons(x, rest) -> {cons}")


def _map(name, behavior, expr):
    return _fold(name, behavior, LIST, "Nil", f"Cons({expr}, {name}(rest))")


def _task(name, steps, public, hidden, mutation, *, template=False, cluster=None, edit_of=None):
    functions = [fn for fn, _, _ in steps]
    header = f"module {name}:\n"
    prose = []
    for fn, behavior, _ in steps:
        header += (
            f"  capability {fn.name}:\n    input: List<Int> xs\n"
            f"    output: {fn.output}\n    intent: {behavior}\n"
        )
        prose.append(f"For {fn.name}, {behavior}.")
    if len(steps) == 2:
        first, second = functions
        functions.append(Function(name, INPUT, second.output))
        header += f"  pipeline {name}:\n    {first.name}(xs) -> {second.name}(items)\n"
        prose.append(f"For {name}, apply {first.name} to xs, then apply {second.name} to its result.")

    def cases(pairs):
        return tuple(Call(functions[-1].name, xs, result) for xs, result in pairs)

    visible = cases(public)
    prose.extend(case.example() for case in visible)
    reference = tuple(code for _, _, code in steps)
    old, new = mutation
    return Task(
        name, "list", cluster or name, tuple(functions), header + examples(visible), "\n".join(prose),
        visible, cases(hidden), reference, tuple(code.replace(old, new) for code in reference), template, edit_of,
    )


def pilot():
    """The sign-filter regression and its opposite stay together in development."""
    for sign, op, result, hidden in (
        ("positive", ">", (3,), (7, 7, 4)),
        ("negative", "<", (-2,), (-971, -613)),
    ):
        step = _fold(
            "keep", f"filter the list to keep only {sign} integers", LIST, "Nil",
            f"match x {op} 0\n      when true -> Cons(x, keep(rest))\n      otherwise -> keep(rest)",
        )
        yield _task(
            f"keep_{sign}", [step], [((-2, 0, 3), result)],
            [((7, -971, 7, 4, -613), hidden), ((), ())],
            ("Cons(x, keep(rest))", "Cons(x, Nil)"), template=sign == "positive", cluster="filter",
        )

    negatives = _fold(
        "losses", "filter negative integers", LIST, "Nil",
        "match x < 0\n      when true -> Cons(x, losses(rest))\n      otherwise -> losses(rest)",
    )
    yield _task(
        "pilot_pipeline", [negatives, _map("squared", "square every element in order", "x * x")],
        [((2, -4, 0), (16,))], [((-3, 7, -123, -3), (9, 15129, 9)), ((), ())],
        ("Cons(x, losses(rest))", "Cons(x, Nil)"), cluster="filter",
    )


def heldout():
    reverse = _step(
        "flip", "reverse list", LIST, "back(xs, Nil)",
        "function back(List<Int> items, List<Int> acc) -> List<Int>\n"
        "  returns match items\n    when Nil -> acc\n    when Cons(x, rest) -> back(rest, Cons(x, acc))\n\n",
    )
    double = _map("scale", "map double over list", "x * 2")
    count = _fold("size", "count elements", "Int", "0", "1 + size(rest)")
    total = _fold("total", "sum all elements", "Int", "0", "x + total(rest)")
    largest = _step(
        "peak", "find maximum in list", "Int", "match xs\n    when Nil -> 0\n    when Cons(x, rest) -> best(rest, x)",
        "function best(List<Int> items, Int top) -> Int\n  returns match items\n"
        "    when Nil -> top\n    when Cons(x, rest) -> match x > top\n"
        "      when true -> best(rest, x)\n      otherwise -> best(rest, top)\n\n",
    )
    yield _task(
        "reverse_order", [reverse], [((3, 9), (9, 3))],
        [((4, 1, 0, 1), (1, 0, 1, 4)), ((-6,), (-6,)), ((), ())],
        ("back(rest, Cons(x, acc))", "match x == 0\n      when true -> back(rest, acc)\n"
                                     "      otherwise -> back(rest, Cons(x, acc))"),
        template=True, cluster="map_order",
    )
    yield _task(
        "double_items", [double], [((2, 3), (4, 6))],
        [((0, -3, 5, -3), (0, -6, 10, -6)), ((), ()), ((7,), (14,))],
        ("Cons(x * 2, scale(rest))", "match x < 0\n      when true -> Cons(x, scale(rest))\n"
                                     "      otherwise -> Cons(x * 2, scale(rest))"),
        template=True, cluster="map_order",
    )
    yield _task(
        "cardinality", [count], [((1, 1, 1), 3)],
        [((), 0), ((9, -3, 0, -3), 4), ((0,), 1)],
        ("1 + size", "x + size"), template=True,
    )
    yield _task(
        "sum_items", [total], [((4, 6), 10)],
        [((), 0), ((3, 0, -9, -9), -15), ((13,), 13)],
        ("x + total(rest)", "match x > 0\n      when true -> x + total(rest)\n      otherwise -> total(rest)"),
        template=True,
    )
    yield _task(
        "largest", [largest], [((1, 5, 1), 5), ((), 0)],
        [((-7, -2, -8), -2), ((2, 8, 8, 3), 8), ((-1,), -1)],
        ("when Cons(x, rest) -> best(rest, x)", "when Cons(x, rest) -> best(xs, 0)"), template=True,
    )
    yield _task(
        "double_backwards", [double, reverse], [((5,), (10,))],
        [((-7, 1, 1, 0), (0, 2, 2, -14)), ((), ()), ((3, 5), (10, 6))],
        ("back(xs, Nil)", "xs"), template=True, cluster="map_order",
    )
    yield _task(
        "triple_items", [_map("scale", "triple each integer in order", "x * 3")], [((2, 1), (6, 3))],
        [((4, -2, 0, 4), (12, -6, 0, 12)), ((5,), (15,)), ((), ())],
        ("Cons(x * 3, scale(rest))", "match x == 0\n      when true -> Nil\n"
                                     "      otherwise -> Cons(x * 3, scale(rest))"),
        cluster="map_order", edit_of="double_items",
    )
    for name, op, change, limit in (
        ("below", "<", None, 2),
        ("through", "<=", "below", 0),
    ):
        replace = _fold(
            "mask", f"replace each x where x {op} 2 by zero and preserve all other elements in order",
            LIST, "Nil", f"match x {op} 2\n      when true -> Cons(0, mask(rest))\n"
            "      otherwise -> Cons(x, mask(rest))",
        )
        yield _task(
            name, [replace], [((-4, 3), (0, 3))],
            [((2, 1, 6, 2), (limit, 0, 6, limit)), ((-5, 5, -2), (0, 5, 0)), ((), ())],
            (f"x {op} 2", "x <= 2" if op == "<" else "x < 2"), cluster="threshold", edit_of=change,
        )
    yield _task(
        "alternating", [_fold("balance", "subtract the second from the first, add the third and alternate signs "
                              "thereafter, starting from zero", "Int", "0", "x - balance(rest)")],
        [((8, 0, 3), 11)], [((7, 1, 9, 3), 12), ((-4, -5), 1), ((), 0)],
        ("x - balance", "x + balance"),
    )
    yield _task(
        "adjacent", [_fold("gaps", "return each next element minus the current one in pair order, "
                           "empty for fewer than two elements", LIST, "Nil",
                           "match rest\n      when Nil -> Nil\n"
                           "      when Cons(y, tail) -> Cons(y - x, gaps(Cons(y, tail)))")],
        [((1, 3), (2,))], [((7, 6, 6, -3), (-1, 0, -9)), ((8,), ()), ((), ())],
        ("gaps(Cons(y, tail))", "gaps(tail)"),
    )
    yield _task(
        "shift_product",
        [_map("raise_each", "add one to each element in order", "x + 1"),
         _fold("product", "multiply all elements, with empty product one", "Int", "1", "x * product(rest)")],
        [((2, 1), 6)], [((2, -1, 5), 0), ((0, -4), -3), ((), 1)],
        ("x * product(rest)", "match x == 0\n      when true -> product(rest)\n"
                              "      otherwise -> x * product(rest)"),
    )
