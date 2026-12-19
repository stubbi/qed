//! `qed-search-eval`: load a corpus into an empty QED database and measure search on it.
//!
//! ```text
//! DATABASE_URL=postgres://qed:qed@localhost:5432/qed qed-search-eval \
//!     --corpus decls.ndjson --mathlib-qr MathlibQR.json --report report.md --records records.jsonl \
//!     --premise-records premises.jsonl
//! ```

use std::io::{BufReader, Write};
use std::path::PathBuf;

use anyhow::{Context, bail};
use clap::Parser;
use sha2::{Digest, Sha256};

use qed_core::read::search::Lanes;
use qed_search_eval::run::{self, Config, Engine};
use qed_search_eval::{corpus, load, premises, sets};

#[derive(Parser)]
#[command(about = "Measure QED's registry search on a Lean corpus")]
struct Args {
    /// The corpus, one JSON record a line, uncompressed; `-` reads it from standard input.
    #[arg(long)]
    corpus: PathBuf,
    /// MathlibQR.json at the pinned commit (`sets::MATHLIB_QR_URL`).
    #[arg(long)]
    mathlib_qr: PathBuf,
    /// How many Mathlib theorems the statement set asks for.
    #[arg(long, default_value_t = 1000)]
    statements: usize,
    /// Where to write the report, in Markdown.
    #[arg(long)]
    report: PathBuf,
    /// Where to write each query's outcome, one JSON object a line.
    #[arg(long)]
    records: PathBuf,
    /// The commit the report names.
    #[arg(long, default_value = "unknown")]
    commit: String,
    /// Search a database this tool loaded before, without loading it again.
    #[arg(long)]
    loaded: bool,
    /// How many Mathlib theorems the premise set asks about; with `--closing 0`, 0 measures no
    /// premise retrieval.
    #[arg(long, default_value_t = 1000)]
    premises: usize,
    /// How many theorems whose proof cites one theorem the closing set asks about.
    #[arg(long, default_value_t = 300)]
    closing: usize,
    /// Where to write each premise query's outcome, one JSON object a line.
    #[arg(long)]
    premise_records: Option<PathBuf>,
    /// The weights of the structural lane to measure, 0 for full text alone.
    #[arg(long, value_delimiter = ',', default_values_t = [0.0, qed_core::read::search::STRUCTURAL_WEIGHT])]
    structural: Vec<f64>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let url = std::env::var("DATABASE_URL").context("DATABASE_URL is not set")?;
    let qr_text = std::fs::read_to_string(&args.mathlib_qr)
        .with_context(|| format!("reading {}", args.mathlib_qr.display()))?;
    let digest = hex::encode(Sha256::digest(qr_text.as_bytes()));
    if digest != sets::MATHLIB_QR_SHA256 {
        bail!(
            "{} has SHA-256 {digest}, not {} of the pinned commit",
            args.mathlib_qr.display(),
            sets::MATHLIB_QR_SHA256
        );
    }
    let mut read = if args.corpus.as_os_str() == "-" {
        corpus::read(std::io::stdin().lock())?
    } else {
        let file = std::fs::File::open(&args.corpus)
            .with_context(|| format!("opening {}", args.corpus.display()))?;
        corpus::read(BufReader::new(file))?
    };
    eprintln!(
        "read {} declarations, {} theorems to list",
        read.declarations,
        read.theorems.len()
    );
    let premise_sets = (args.premises + args.closing > 0)
        .then(|| premises::sets(&read, args.premises, args.closing, premises::STOP));
    if let Some(s) = &premise_sets {
        eprintln!("premise sets: {} theorems asked about", s.goals.len());
        premises::withhold(&mut read.theorems, s);
    }
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(10)
        .connect(&url)
        .await?;
    let loaded = if args.loaded {
        load::Loaded::default()
    } else {
        let l = load::load(&pool, &read.theorems).await?;
        eprintln!(
            "loaded {} theorems and {} shapes in {:.0} s",
            l.theorems, l.shapes, l.seconds
        );
        l
    };
    let index = sets::Index::new(&read.theorems, &read.renamed);
    let mut items = sets::mathlib_qr(&qr_text, &index)?;
    let statements = sets::statements(&read.theorems, "Mathlib", args.statements);
    let long = sets::long_queries(&read.theorems);
    let mut records = Vec::new();
    // A lookup uses the lane's candidates, not its weight: once without it, once with it.
    let mut lookup_weights: Vec<f64> = Vec::new();
    for &w in &args.structural {
        if !lookup_weights.iter().any(|x| (*x > 0.0) == (w > 0.0)) {
            lookup_weights.push(w);
        }
    }
    for engine in [Engine::Search, Engine::FindStatement] {
        let weights = match engine {
            Engine::Search => &args.structural,
            Engine::FindStatement => &lookup_weights,
        };
        for &structural in weights {
            let config = Config {
                engine,
                lanes: Lanes { structural },
            };
            eprintln!("running {}", config.label());
            if engine == Engine::Search {
                records.extend(run::run(&pool, config, &items).await?);
            }
            records.extend(run::run(&pool, config, &statements).await?);
            if engine == Engine::Search {
                records.extend(run::run(&pool, config, &long).await?);
            }
        }
    }
    let premise_outcomes = match &premise_sets {
        Some(s) => Some(premises::run(&pool, &read.theorems, s).await?),
        None => None,
    };
    items.extend(statements);
    items.extend(long);
    let ctx = run::Context {
        commit: args.commit,
        declarations: read.declarations,
        theorems: read.theorems.len(),
        auxiliary: read.auxiliary,
        unrewritten: read.unrewritten,
        load_seconds: loaded.seconds,
    };
    let mut report = run::report(&ctx, &items, &records);
    if let (Some(s), Some((outcomes, coverage))) = (&premise_sets, &premise_outcomes) {
        report.push_str(&premises::report(s, outcomes, *coverage));
        if let Some(path) = &args.premise_records {
            let mut out = std::io::BufWriter::new(std::fs::File::create(path)?);
            for o in outcomes {
                serde_json::to_writer(&mut out, o)?;
                out.write_all(b"\n")?;
            }
            out.flush()?;
        }
    }
    std::fs::write(&args.report, report)?;
    let mut out = std::io::BufWriter::new(std::fs::File::create(&args.records)?);
    for r in &records {
        serde_json::to_writer(&mut out, r)?;
        out.write_all(b"\n")?;
    }
    out.flush()?;
    eprintln!(
        "wrote {} and {}",
        args.report.display(),
        args.records.display()
    );
    Ok(())
}
