"""Application contracts, independent subprocess cases and fixture responses."""

from .suite import Function, Invocation, Task

WRAPPER = (
    "The wrapper parses arguments and environment, then prints the returned integer with a newline. "
    "Parsing errors go to stderr with exit 1 before the function runs. Success exits 0."
)


def _case(args, output, **env):
    return Invocation(tuple(args), f"{output}\n", env)


def _error(args, message, **env):
    return Invocation(tuple(args), "", env, message + "\n", 1)


def _app(name, declarations, behavior, body, mutation, public, hidden, *, api=(), edit_of=None):
    """Declarations are in wrapper parameter order. Only visible cases enter either description."""
    args, env, params, prose = [], [], [], []
    for decl in declarations:
        fields = decl.split()
        if "from" in fields:
            ty, binding, _, var, *default = fields
            env.append(f"    - {decl}")
            desc = f"Set {binding} from {ty} environment variable {var}"
        elif fields[0].startswith("--"):
            binding = fields[0][2:]
            ty = fields[1] if len(fields) > 1 else "Bool"
            default = fields[2:] if len(fields) > 1 else ["default", "false"]
            args.append(f"    flag: {decl}")
            desc = f"Read {fields[0]} as {ty}"
        elif fields[0] == "verb":
            binding, ty, default = fields[1], "String", []
            args.append(f"    verb: {binding}")
            desc = f"Use the first positional as the String verb {binding}"
        else:
            binding, ty = fields
            args.append(f"    positional: {decl}")
            default = []
            desc = f"Read positional {binding} as {ty}"
        prose.append(desc + (f" with default {default[1]}." if default else " (required)."))
        params.append((binding, ty))

    main = Function("main", tuple(params), "Int")
    modules = {}
    apis = []
    for module, fn, expression in api:
        modules.setdefault(module, "import builtins\n\n" if "builtins." in expression else "")
        modules[module] += f"pub {fn.synapse_signature}\n  returns {expression}\n\n"
        apis.append((module, fn))

    description = " ".join([behavior, WRAPPER, "Public examples", *(case.example() for case in public)])
    lines = [f"application {name}:"]
    if args:
        lines.extend(["  args:", *args])
    if env:
        lines.extend(["  environment:", *env])
    imports = list(modules)
    if "builtins." in body:
        imports.append("builtins")
    if imports:
        lines.extend(["  capabilities:", *(f"    {module}: import" for module in imports)])
        lines.extend(["  intent:", f"    description: {description}", "    properties:"])
        for module in imports:
            purpose = "print the requested line" if module == "builtins" else "perform the specified calls"
            lines.append(f"      - uses {module} to {purpose}")
            prose.append(f"Use {module} to {purpose}.")
    else:
        lines.append(f"  intent: {description}")
    code = "".join(f"import {module}\n" for module in imports) + main.synapse_signature + "\n  " + body + "\n"
    old, new = mutation
    return Task(
        name, "api" if api else "cli", edit_of or name, (main,), "\n".join(lines) + "\n",
        " ".join([*prose, description]), tuple(public), tuple(hidden), (code,), (code.replace(old, new),),
        edit_of=edit_of, modules=modules, apis=tuple(apis),
    )


def _choose(test, yes, no):
    return f"match {test}\n    when true -> {yes}\n    otherwise -> {no}"


def _print(expr):
    return f"value _ = builtins.print({expr})\n  returns 0"


def _fn(module, name, params, body, output="Int"):
    return module, Function(name, tuple((p, "Int") for p in params.split()), output), body


def pilot():
    yield _app(
        "pilot_echo", ("--echo", "word String"),
        "If echo is set print word twice on one line. Otherwise print word once. Return zero.",
        "value text = " + _choose("echo", "builtins.concat(word, word)", "word") + "\n  " + _print("text"),
        ("builtins.concat(word, word)", "word"),
        [_case(["hello"], "hello\n0")],
        [_case(["--echo", "violet"], "violetviolet\n0"), _error([], "missing required argument: word")],
    )
    yield _app(
        "pilot_tiles", ("width Int", "height Int"),
        "Call tiles.area on width and height, then return tiles.crates of that area.",
        "returns tiles.crates(tiles.area(width, height))", ("height))", "width))"),
        [_case(["2", "2"], 1)], [_case(["5", "3"], 4), _case(["4", "1"], 1)],
        api=(_fn("tiles", "area", "w h", "w * h"), _fn("tiles", "crates", "n", "(n + 3) / 4")),
    )


def cli():
    yield _app(
        "salute", ("--formal", "name String"),
        'Print "Hello " followed by name when formal, otherwise "Hi " followed by name. Return zero.',
        'value greet = ' + _choose("formal", '"Hello "', '"Hi "') + "\n  " + _print("builtins.concat(greet, name)"),
        ('"Hello "', '"Hi "'), [_case(["Kim"], "Hi Kim\n0")],
        [_case(["--formal", "Jo Li"], "Hello Jo Li\n0"), _case(["Ána"], "Hi Ána\n0"),
         _error(["--bad"], "unknown flag: --bad"), _error([], "missing required argument: name")],
    )
    yield _app(
        "route", ("--host String default local", "topic String", 'String sep from SEP default "/"'),
        "Print host, sep and topic together in that order. Return zero.",
        _print("builtins.concat(host, builtins.concat(sep, topic))"), ("sep, topic", '"/", topic'),
        [_case(["logs"], "local/logs\n0")],
        [_case(["news", "--host", "remote"], "remote::news\n0", SEP="::"),
         _case(["tags"], "localtags\n0", SEP=""), _error(["--host"], "missing value for --host")],
    )
    yield _app(
        "quantity", ("--count Int", "--offset Int default -1"),
        "Return count plus offset.", "returns count + offset", ("+ offset", "- 1"),
        [_case(["--count", "5"], 4)],
        [_case(["--offset", "3", "--count", "-1"], 2), _error([], "missing required flag: --count"),
         _error(["--count", "NaN"], "invalid integer"), _error(["x"], "unexpected argument: x")],
    )
    for name, op, opposite, expected in (("above", ">", ">=", 0), ("at_least", ">=", ">", 1)):
        yield _app(
            name, ("--limit Int default 4", "n Int"), f"Return one if n {op} limit, otherwise zero.",
            "returns " + _choose(f"n {op} limit", "1", "0"), (f"n {op}", f"n {opposite}"),
            [_case(["7"], 1), _case(["3"], 0)],
            [_case(["4"], expected), _case(["--limit", "12", "10"], 0), _error(["?"], "invalid integer")],
            edit_of="above" if name == "at_least" else None,
        )
    yield _app(
        "combine", ("--subtract Bool default false", "left Int", "right Int"),
        "Return left minus right if subtract is true, otherwise their sum.",
        "returns " + _choose("subtract", "left - right", "left + right"), ("left - right", "right - left"),
        [_case(["2", "5"], 7)],
        [_case(["2", "--subtract", "true", "5"], -3), _case(["--subtract", "false", "-4", "2"], -2),
         _error(["--subtract", "yes"], "invalid boolean")],
    )
    yield _app(
        "destination", ("--local", "String region from REGION"),
        'Print "here" if local is set, otherwise print region. Return zero.',
        "value target = " + _choose("local", '"here"', "region") + "\n  " + _print("target"),
        ('"here"', "region"), [_case([], "west\n0", REGION="west")],
        [_case(["--local"], "here\n0", REGION="east"), _case([], "north\n0", REGION="north"),
         _error(["--local"], "missing required environment variable: REGION")],
    )
    yield _app(
        "gate", ("label String", "Bool enabled from ENABLED default false"),
        'Print label when enabled, otherwise print "blocked". Return zero.',
        "value text = " + _choose("enabled", "label", '"blocked"') + "\n  " + _print("text"),
        ("true -> label", 'true -> "open"'), [_case(["Go"], "blocked\n0")],
        [_case(["Run"], "Run\n0", ENABLED="true"), _case(["X"], "blocked\n0", ENABLED="false"),
         _error(["Y"], "invalid boolean", ENABLED="1")],
    )
    yield _app(
        "priority", ("--quiet", "--force", "String label from LABEL default ready"),
        "Print label unless quiet is set. Force overrides quiet. Return zero.",
        "returns " + _choose("force || quiet == false", "builtins.print(label)", "0"),
        ("force || ", ""), [_case([], "ready\n0")],
        [_case(["--quiet"], 0), _case(["--quiet", "--force"], "ok\n0", LABEL="ok"),
         _error(["--silent"], "unknown flag: --silent")],
    )
    yield _app(
        "dispatch", ("verb action", "--amount Int default 1"),
        'For "add" return amount, for "remove" return its negation, and for other actions return zero.',
        'returns match action\n    when "add" -> amount\n    when "remove" -> 0 - amount\n    otherwise -> 0',
        ("0 - amount", "amount"), [_case(["add"], 1)],
        [_case(["--amount", "7", "remove"], -7), _case(["check"], 0), _error([], "missing required argument: action")],
    )
    yield _app(
        "units", ("n Int", "Int scale from SCALE default 1", "Int bias from BIAS default 0"),
        "Multiply n by scale and then add bias.", "returns n * scale + bias",
        ("n * scale + bias", "(n + bias) * scale"),
        [_case(["-2"], -2)],
        [_case(["3"], 14, SCALE="4", BIAS="2"), _case(["-1"], -5, BIAS="-4"),
         _error(["7"], "invalid integer", SCALE="many")],
    )
    yield _app(
        "fallback", ("--title String default auto", "String caption from CAPTION default none"),
        'Print title unless its value is "auto", in which case print caption. Return zero.',
        'value chosen = match title\n    when "auto" -> caption\n    otherwise -> title\n  ' + _print("chosen"),
        ("otherwise -> title", "otherwise -> caption"), [_case([], "none\n0")],
        [_case(["--title", "custom"], "custom\n0", CAPTION="old"), _case([], "sky\n0", CAPTION="sky"),
         _error(["--title"], "missing value for --title")],
    )


def api():
    """Each second variant changes one requirement with the same public API."""
    fare = (_fn("fare", "price", "km", "km * 3"),
            _fn("fare", "cap", "n", _choose("n > 20", "20", "n")))
    for name, first, second, expected in (
        ("cap_price", "price", "cap", (20, 20)), ("cap_distance", "cap", "price", (30, 60)),
    ):
        expression = f"fare.{second}(fare.{first}(km))"
        yield _app(
            name, ("km Int",), f"Apply fare.{first} to km and return fare.{second} of the result.",
            "returns " + expression, (expression, f"fare.{first}(fare.{second}(km))"),
            [_case(["2"], 6)], [_case(["10"], expected[0]), _case(["21"], expected[1]), _case(["0"], 0)],
            api=fare, edit_of="cap_price" if name == "cap_distance" else None,
        )

    packages = (_fn("boxes", "half", "n", "n / 2"), _fn("boxes", "pack", "n", "((n + 4) / 5) * 5"))
    for name, repeat, expected in (("half_pack", False, (5, 10)), ("quarter_pack", True, (5, 5))):
        source = "boxes.half(boxes.half(n))" if repeat else "boxes.half(n)"
        yield _app(
            name, ("n Int",),
            f"Apply boxes.half {'twice' if repeat else 'once'} to n and return boxes.pack of the result.",
            f"returns boxes.pack({source})", (source, "boxes.half(n)" if repeat else "boxes.half(boxes.half(n))"),
            [_case(["8"], 5)], [_case(["11"], expected[0]), _case(["14"], expected[1]), _case(["0"], 0)],
            api=packages, edit_of="half_pack" if repeat else None,
        )

    stock = (_fn("stock", "ready", "raw held", "raw - held"),
             _fn("stock", "enough", "left minimum", "left >= minimum", "Bool"))
    for name, strict in (("reserve", False), ("reserve_extra", True)):
        minimum = "need + 1" if strict else "need"
        yield _app(
            name, ("--need Int default 3", "raw Int", "held Int"),
            f"Compute stock.ready of raw and held. Return one if stock.enough of that result and {minimum} "
            "is true, otherwise zero.",
            "returns " + _choose(f"stock.enough(stock.ready(raw, held), {minimum})", "1", "0"),
            (f", {minimum})", ", need)" if strict else ", need + 1)"),
            [_case(["8", "2"], 1)], [_case(["8", "5"], 0 if strict else 1), _case(["3", "5"], 0),
                                      _case(["--need", "2", "5", "1"], 1)],
            api=stock, edit_of="reserve" if strict else None,
        )

    labels = (
        ("labels", Function("wrap", (("text", "String"),), "String"),
         'builtins.concat("[", builtins.concat(text, "]"))'),
        ("labels", Function("star", (("text", "String"),), "String"), 'builtins.concat("*", text)'),
    )
    for name, first, last, expected in (
        ("outer_star", "wrap", "star", "*[Kay]"), ("inner_star", "star", "wrap", "[*Kay]"),
    ):
        yield _app(
            name, ("--mark", "text String"),
            f"When marked with --mark, apply labels.{first} to text and then labels.{last} to its result. "
            "Otherwise apply only labels.wrap. Print the result and return zero.",
            "value label = " + _choose("mark", f"labels.{last}(labels.{first}(text))", "labels.wrap(text)")
            + "\n  " + _print("label"),
            (f"labels.{last}(labels.{first}", f"labels.{first}(labels.{last}"),
            [_case(["Ada"], "[Ada]\n0")], [_case(["--mark", "Kay"], expected + "\n0"), _case([""], "[]\n0"),
                                           _case(["X Y"], "[X Y]\n0")],
            api=labels, edit_of="outer_star" if name == "inner_star" else None,
        )

    wind = (_fn("wind", "load", "speed", "speed * speed"),
            _fn("safety", "alert", "n", _choose("n >= 25", '"red"', '"green"'), "String"))
    for name, margin in (("breeze", 4), ("gust", 9)):
        yield _app(
            name, ("--wet", "speed Int"),
            f"Compute wind.load of speed. If wet add {margin} to the load. "
            "Print safety.alert of the resulting load and return zero.",
            "value amount = " + _choose("wet", str(margin), "0") + "\n  "
            + _print("safety.alert(wind.load(speed) + amount)"),
            (f"true -> {margin}", f"true -> {13 - margin}"),
            [_case(["2"], "green\n0")], [_case(["--wet", "4"], "red\n0" if margin == 9 else "green\n0"),
                                        _case(["5"], "red\n0"), _case(["4"], "green\n0")],
            api=wind, edit_of="breeze" if name == "gust" else None,
        )

    clock = (_fn("clock", "minutes", "h m", "h * 60 + m"), _fn("clock", "day", "t", "t % 1440"))
    for name, op, expected in (("east", "+", (5, 55)), ("west", "-", (1425, 35))):
        yield _app(
            name, ("hour Int", "minute Int", "Int offset from OFFSET default 0"),
            f"Compute clock.minutes of hour and minute. Return clock.day of that result {op} offset.",
            f"returns clock.day(clock.minutes(hour, minute) {op} offset)",
            (f"{op} offset", "- offset" if op == "+" else "+ offset"),
            [_case(["1", "30"], 90)], [_case(["23", "55"], expected[0], OFFSET="10"),
                                       _case(["0", "45"], expected[1], OFFSET="10"), _case(["24", "0"], 0)],
            api=clock, edit_of="east" if name == "west" else None,
        )
