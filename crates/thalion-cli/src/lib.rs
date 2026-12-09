#[macro_use]
extern crate rust_i18n;

i18n!("locales", fallback = "en");

mod app;
mod cli;
mod connection;
mod eval;
mod interactive;
mod resume;

pub async fn run() -> anyhow::Result<()> {
    cli::run().await
}
