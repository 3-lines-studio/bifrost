pub async fn run(args: &[String]) -> Result<bool, Box<dyn std::error::Error>> {
    match args.first().map(|s| s.as_str()) {
        Some("ping") => {
            println!("pong");
            Ok(true)
        }
        _ => Ok(false),
    }
}
