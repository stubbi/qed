#[tokio::test]
async fn kube_client_initializes_tls_in_a_fresh_process() -> anyhow::Result<()> {
    // This integration test has its own process. Client::try_default delegates to this
    // constructor after loading configuration, and the constructor needs no live cluster.
    let config = kube::Config::new("https://127.0.0.1:6443".parse()?);
    kube::Client::try_from(config)?;
    Ok(())
}
