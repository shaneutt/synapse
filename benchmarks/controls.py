"""Trusted Rust implementations for offline checks of the complete schedule."""

from .suite import Task

# A body for every required public function in declaration order.
BODIES = {
    "keep_positive": ("xs.into_iter().filter(|x| *x > 0).collect()",),
    "keep_negative": ("xs.into_iter().filter(|x| *x < 0).collect()",),
    "pilot_pipeline": (
        "xs.into_iter().filter(|x| *x < 0).collect()",
        "xs.into_iter().map(|x| x*x).collect()", "squared(losses(xs))",
    ),
    "pilot_echo": ('println!("{}{}", word, if echo { &word } else { "" }); 0',),
    "pilot_tiles": ("crate::tiles::crates(crate::tiles::area(width, height))",),
    "reverse_order": ("xs.into_iter().rev().collect()",),
    "double_items": ("xs.into_iter().map(|x| x*2).collect()",),
    "cardinality": ("xs.len() as i64",),
    "sum_items": ("xs.into_iter().sum()",),
    "largest": ("xs.into_iter().max().unwrap_or(0)",),
    "double_backwards": (
        "xs.into_iter().map(|x| x*2).collect()", "xs.into_iter().rev().collect()", "flip(scale(xs))",
    ),
    "triple_items": ("xs.into_iter().map(|x| x*3).collect()",),
    "below": ("xs.into_iter().map(|x| if x < 2 { 0 } else { x }).collect()",),
    "through": ("xs.into_iter().map(|x| if x <= 2 { 0 } else { x }).collect()",),
    "alternating": ("xs.into_iter().rev().fold(0, |a,x| x-a)",),
    "adjacent": ("xs.windows(2).map(|w| w[1]-w[0]).collect()",),
    "shift_product": (
        "xs.into_iter().map(|x| x+1).collect()", "xs.into_iter().product()", "product(raise_each(xs))",
    ),
    "salute": ('println!("{} {name}", if formal { "Hello" } else { "Hi" }); 0',),
    "route": ('println!("{host}{sep}{topic}"); 0',),
    "quantity": ("count + offset",),
    "above": ("(n > limit) as i64",),
    "at_least": ("(n >= limit) as i64",),
    "combine": ("if subtract { left-right } else { left+right }",),
    "destination": ('println!("{}", if local { "here" } else { &region }); 0',),
    "gate": ('println!("{}", if enabled { &label } else { "blocked" }); 0',),
    "priority": ('if force || !quiet { println!("{label}"); } 0',),
    "dispatch": ('match action.as_str() { "add"=>amount, "remove"=>-amount, _=>0 }',),
    "units": ("n * scale + bias",),
    "fallback": ('println!("{}", if title == "auto" { caption } else { title }); 0',),
    "cap_price": ("use crate::fare::*; cap(price(km))",),
    "cap_distance": ("use crate::fare::*; price(cap(km))",),
    "half_pack": ("use crate::boxes::*; pack(half(n))",),
    "quarter_pack": ("use crate::boxes::*; pack(half(half(n)))",),
    "reserve": ("use crate::stock::*; enough(ready(raw, held), need) as i64",),
    "reserve_extra": ("use crate::stock::*; enough(ready(raw, held), need + 1) as i64",),
    "outer_star": ('use crate::labels::*; println!("{}", if mark { star(wrap(text)) } else { wrap(text) }); 0',),
    "inner_star": ('use crate::labels::*; println!("{}", wrap(if mark { star(text) } else { text })); 0',),
    "breeze": ('println!("{}", crate::safety::alert(crate::wind::load(speed) + if wet {4} else {0})); 0',),
    "gust": ('println!("{}", crate::safety::alert(crate::wind::load(speed) + if wet {9} else {0})); 0',),
    "east": ("use crate::clock::*; day(minutes(hour, minute) + offset)",),
    "west": ("use crate::clock::*; day(minutes(hour, minute) - offset)",),
}


def rust(task: Task) -> str:
    return "\n".join(
        f"{fn.rust_signature} {{ {body} }}" for fn, body in zip(task.functions, BODIES[task.id], strict=True)
    )


def fixture(task: Task, path: str):
    replies = iter((rust(task),) if path in "AB" else task.reference)

    def respond(prompt, **limits):
        return dict(text=next(replies), input_tokens=0, output_tokens=0, cost_microusd=None)

    return respond
