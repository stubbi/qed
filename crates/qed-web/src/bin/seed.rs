//! `qed-seed`: fill a local database with development fixtures.
//!
//! ```text
//! DATABASE_URL=postgres://qed@127.0.0.1:5434/qed_web qed-seed --reset [--pairs pairs-full.json]
//! ```

use qed_web::seed::{self, Options};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "qed-seed [--reset] [--pairs FILE] [--allow-remote]\n\n\
             Applies the migrations, then writes development fixtures: Mathlib theorems, three runs with real\n\
             Lean logs, and the pairs of one repository as pending candidates (the embedded sample, or FILE\n\
             from fixtures/pairs_extract.py). Every verdict it writes is marked as a fixture.\n\
             Reads DATABASE_URL (default postgres://qed@127.0.0.1:5434/qed_web)."
        );
        return Ok(());
    }
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://qed@127.0.0.1:5434/qed_web".into());
    seed::check_target(&url, args.iter().any(|a| a == "--allow-remote"))?;
    let pairs_path = args
        .iter()
        .position(|a| a == "--pairs")
        .and_then(|i| args.get(i + 1))
        .cloned();
    let opts = Options {
        pairs_path,
        reset: args.iter().any(|a| a == "--reset"),
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await?;
    let started = std::time::Instant::now();
    let s = seed::run(&pool, &opts).await?;
    // Fresh statistics and visibility maps, so the first page loads use the indexes.
    sqlx::query("vacuum analyze").execute(&pool).await?;
    println!(
        "seeded {} theorems, {} verifications, {} candidates, {} log entries in {:.1} s. All verdicts are development fixtures.",
        s.theorems,
        s.verifications,
        s.candidates,
        s.log_entries,
        started.elapsed().as_secs_f64()
    );
    Ok(())
}
