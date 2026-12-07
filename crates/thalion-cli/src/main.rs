#[tokio::main]
async fn main() {
    if let Err(error) = thalion_cli::run().await {
        use std::io::Write;

        let _ = writeln!(std::io::stderr().lock(), "{error}");
        std::process::exit(1);
    }
}
