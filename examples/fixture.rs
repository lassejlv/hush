//! Renders a fake mail screenshot full of personal details, the fixture Hush's scenes and tests
//! scan. `cargo run --example fixture -- --snap assets/sample.png --scale 2 --theme light`

use rune::{AppSpec, Cx, El, col, row, text};
use rune_kit::Kit;

const LINES: &[&str] = &[
    "Hi Mads, here are the details for the transfer.",
    "Phone: +45 28 91 44 07",
    "Card: 4242 4242 4242 4242",
    "IBAN: DK50 0040 0440 1162 43",
    "CPR: 010190-1234",
    "OPENAI_API_KEY=sk-proj-Q7vXk2LmN9pR4tYw8ZbC",
    "Server: 192.168.1.42",
    "See you Thursday at 14:30.",
];

fn view(_: &(), cx: &mut Cx<()>) -> El {
    let k = Kit::neutral(cx.system_dark());
    let c = &k.c;
    let mut body = col().gap(10.0);
    for line in LINES {
        body = body.child(text(*line).font(k.ty.body).color(c.text_base));
    }
    col()
        .w_full()
        .h_full()
        .padding(36.0)
        .gap(18.0)
        .fill(c.page)
        .child(
            text("Re: Invoice for November")
                .font(k.ty.ui_medium)
                .color(c.text_base),
        )
        .child(
            col()
                .gap(4.0)
                .child(
                    text("From: Lasse Vestergaard <lasse@vestergaard.dk>")
                        .font(k.ty.small)
                        .color(c.text_muted),
                )
                .child(
                    text("To: billing@acme-corp.io")
                        .font(k.ty.small)
                        .color(c.text_muted),
                ),
        )
        .child(row().h(1.0).w_full().fill(c.border_base))
        .child(body)
}

fn main() {
    rune::App::new(AppSpec::new("Mail", (560.0, 420.0), || (), view)).run();
}
