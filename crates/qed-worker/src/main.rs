fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!(
            "{}",
            qed_core::build::BuildInfo::current().line("qed-worker")
        );
        return;
    }
    println!("qed-worker");
}
