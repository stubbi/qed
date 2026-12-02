fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("{}", qed_core::build::BuildInfo::current().line("qed-web"));
        return;
    }
    println!("qed-web");
}
