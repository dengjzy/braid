#![forbid(unsafe_code)]
mod api;
#[path = "../device_art.rs"]
mod device_art;
#[path = "../diagram.rs"]
mod diagram;
mod model;
#[cfg(test)]
mod tests;
#[path = "../ui.rs"]
pub mod ui;
mod view;
fn main() {
    rune::run(rune::AppSpec {
        setup: Some(model::State::setup),
        poll: Some(model::State::poll),
        ..rune::AppSpec::new("Braid", (1180., 780.), model::State::init, view::view)
    });
}
