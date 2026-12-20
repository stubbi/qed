//! `qed-worker limits`: show, set and reset the limits of an account or a plan
//! (`qed_core::db::account_limits`; docs/operations.md, "Limits per account").

use clap::{Args, Subcommand};
use qed_core::db::account_limits::{self as db, Change, Limit, Target};

#[derive(Subcommand)]
pub enum Cmd {
    /// The limits in force for an account (its id or handle, such as alice or github:alice) or a
    /// plan (plan:default), and where each comes from.
    Show { target: String },
    /// Set limits on an account, as overrides of its plan, or on a plan (plan:default), for every
    /// account on it without an override. Refuses a value outside a limit's bounds.
    Set {
        target: String,
        #[command(flatten)]
        values: Values,
        /// Move the account to this plan.
        #[arg(long)]
        plan: Option<String>,
        /// Why, in a few words. Kept with the change, and on the account.
        #[arg(long)]
        note: Option<String>,
        /// Who makes the change. Defaults to $QED_OPERATOR.
        #[arg(long)]
        by: Option<String>,
    },
    /// Clear every override of an account: it gets its plan's values again.
    Reset {
        target: String,
        #[arg(long)]
        note: Option<String>,
        /// Who makes the change. Defaults to $QED_OPERATOR.
        #[arg(long)]
        by: Option<String>,
    },
}

/// One flag per limit, named as the limit.
#[derive(Args)]
pub struct Values {
    #[arg(long)]
    api_requests_per_minute: Option<i64>,
    #[arg(long)]
    mcp_requests_per_minute: Option<i64>,
    #[arg(long)]
    drafts_per_hour: Option<i64>,
    #[arg(long)]
    batch_items_per_hour: Option<i64>,
    #[arg(long)]
    batch_bytes_per_hour: Option<i64>,
    #[arg(long)]
    batch_items_in_flight: Option<i64>,
    #[arg(long)]
    check_requests_per_minute: Option<i64>,
    #[arg(long)]
    export_checks_in_flight: Option<i64>,
    #[arg(long)]
    kernel_seconds_past_30s_per_month: Option<i64>,
    #[arg(long)]
    upload_bytes_per_day: Option<i64>,
}

impl Values {
    fn given(&self) -> Vec<(Limit, i64)> {
        [
            (Limit::ApiRequestsPerMinute, self.api_requests_per_minute),
            (Limit::McpRequestsPerMinute, self.mcp_requests_per_minute),
            (Limit::DraftsPerHour, self.drafts_per_hour),
            (Limit::BatchItemsPerHour, self.batch_items_per_hour),
            (Limit::BatchBytesPerHour, self.batch_bytes_per_hour),
            (Limit::BatchItemsInFlight, self.batch_items_in_flight),
            (
                Limit::CheckRequestsPerMinute,
                self.check_requests_per_minute,
            ),
            (Limit::ExportChecksInFlight, self.export_checks_in_flight),
            (
                Limit::KernelSecondsPast30sPerMonth,
                self.kernel_seconds_past_30s_per_month,
            ),
            (Limit::UploadBytesPerDay, self.upload_bytes_per_day),
        ]
        .into_iter()
        .filter_map(|(limit, value)| value.map(|v| (limit, v)))
        .collect()
    }
}

/// Who runs a command that changes something: `--by`, else `$QED_OPERATOR`, else nobody, which the
/// change refuses.
pub fn operator(by: Option<String>) -> String {
    by.or_else(|| std::env::var("QED_OPERATOR").ok())
        .unwrap_or_default()
}

pub async fn run(database_url: &str, cmd: &Cmd) -> anyhow::Result<()> {
    let pool = qed_core::db::connect(database_url, 2, 10_000).await?;
    match cmd {
        Cmd::Show { target } => {
            let target = db::resolve(&pool, target).await?;
            match &target {
                Target::Plan(name) => {
                    print!("{}", db::table(&db::plan(&pool, name).await?));
                }
                Target::Account { id, .. } => {
                    println!("{target}");
                    print!("{}", db::table(&db::load(&pool, *id).await?));
                    if let Some(note) = db::note(&pool, *id).await? {
                        println!("note {note}");
                    }
                    let granted = db::has_batch_grant(&pool, *id).await?;
                    println!(
                        "batch access {}",
                        if granted {
                            "granted"
                        } else {
                            "none (issue-verification-token grants it)"
                        }
                    );
                }
            }
        }
        Cmd::Set {
            target,
            values,
            plan,
            note,
            by,
        } => {
            let change = Change {
                values: values.given(),
                plan: plan.clone(),
                note: note.clone(),
            };
            anyhow::ensure!(
                !change.values.is_empty() || change.plan.is_some() || change.note.is_some(),
                "give a limit to set, such as --batch-items-per-hour 100000, or --plan or --note"
            );
            let target = db::resolve(&pool, target).await?;
            let changed = db::set(&pool, &target, &change, &operator(by.clone())).await?;
            report(&target, &changed);
        }
        Cmd::Reset { target, note, by } => {
            let target = db::resolve(&pool, target).await?;
            let Target::Account { id, .. } = &target else {
                anyhow::bail!("reset clears an account's overrides; a plan has none");
            };
            let changed = db::reset(&pool, *id, note.as_deref(), &operator(by.clone())).await?;
            report(&target, &changed);
        }
    }
    Ok(())
}

fn report(target: &Target, changed: &db::Changed) {
    let lines = changed.lines();
    if lines.is_empty() {
        eprintln!("{target}: nothing changed.");
        return;
    }
    eprintln!("{target}:");
    for line in lines {
        eprintln!("  {line}");
    }
    eprintln!(
        "Kept in account_limit_changes. The site applies it within {} s.",
        db::CACHE_TTL.as_secs()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Line {
        #[command(subcommand)]
        cmd: Cmd,
    }

    fn parse(args: &[&str]) -> Result<Cmd, clap::Error> {
        Line::try_parse_from(std::iter::once("limits").chain(args.iter().copied())).map(|l| l.cmd)
    }

    /// Every limit has its flag, named as the limit; a value is a whole number.
    #[test]
    fn a_flag_per_limit_named_as_the_limit() {
        for limit in Limit::ALL {
            let flag = format!("--{}", limit.name().replace('_', "-"));
            let Ok(Cmd::Set { target, values, .. }) = parse(&["set", "alice", &flag, "7"]) else {
                panic!("{flag}");
            };
            assert_eq!(target, "alice");
            assert_eq!(values.given(), vec![(limit, 7)], "{flag}");
        }
        let Ok(Cmd::Set {
            target,
            values,
            note,
            by,
            plan,
        }) = parse(&[
            "set",
            "plan:default",
            "--drafts-per-hour",
            "30",
            "--batch-items-per-hour",
            "100000",
            "--note",
            "verification run",
            "--by",
            "the owner",
        ])
        else {
            panic!("set");
        };
        assert_eq!(target, "plan:default");
        assert_eq!(
            values.given(),
            vec![
                (Limit::DraftsPerHour, 30),
                (Limit::BatchItemsPerHour, 100_000)
            ]
        );
        assert_eq!(
            (note.as_deref(), by.as_deref(), plan),
            (Some("verification run"), Some("the owner"), None)
        );
        assert!(parse(&["set", "alice", "--batch-items-per-hour", "many"]).is_err());
        assert!(parse(&["set", "alice", "--items-per-hour", "1"]).is_err());
        assert!(matches!(parse(&["show", "alice"]), Ok(Cmd::Show { .. })));
        assert!(matches!(
            parse(&["reset", "github:alice", "--note", "run over"]),
            Ok(Cmd::Reset { .. })
        ));
        assert!(parse(&["show"]).is_err());
    }

    #[test]
    fn the_operator_comes_from_by_first() {
        assert_eq!(operator(Some("the owner".into())), "the owner");
    }
}
