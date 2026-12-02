fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!(
            "{}",
            qed_core::build::BuildInfo::current().line("qed-verify")
        );
        return;
    }
    println!("qed-verify");
}
