//! Writes the sample database as SQL: `cargo run --example night_trains [scale]`.

fn main() {
    let scale = std::env::args().nth(1).map_or(1.0, |s| s.parse().expect("it is a number"));
    for statement in samples::night_trains(scale) {
        println!("{statement};");
    }
}
