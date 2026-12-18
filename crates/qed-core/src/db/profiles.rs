//! What an account says about itself: biography, affiliation, location, website, ORCID iD and up
//! to six pinned results (`migrations/0424_native_profiles.sql`). These are the account's own
//! words and are shown as such. They never change a verdict.

use std::fmt;

use schemars::JsonSchema;
use serde::Deserialize;
use sqlx::PgPool;
use uuid::Uuid;

/// Most results an account pins.
pub const MAX_PINS: usize = 6;

/// The fields as a person sends them: every one a string, empty when unset.
#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ProfileInput {
    pub biography: String,
    pub affiliation: String,
    pub location: String,
    pub website: String,
    pub orcid: String,
}

/// The fields as stored.
#[derive(Debug, Clone, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct Fields {
    pub biography: String,
    pub affiliation: String,
    pub location: String,
    pub website: Option<String>,
    pub orcid: Option<String>,
    pub pinned: Vec<Uuid>,
}

/// The text fields that have a length limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Biography,
    Affiliation,
    Location,
    Website,
}

impl Field {
    /// The name people read in a message.
    pub fn label(self) -> &'static str {
        match self {
            Field::Biography => "Biography",
            Field::Affiliation => "Affiliation",
            Field::Location => "Location",
            Field::Website => "Website",
        }
    }

    /// The name of the field in forms and in the API.
    pub fn key(self) -> &'static str {
        match self {
            Field::Biography => "biography",
            Field::Affiliation => "affiliation",
            Field::Location => "location",
            Field::Website => "website",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldError {
    /// The field and its limit in characters.
    TooLong(Field, usize),
    Website,
    Orcid,
    Pin,
    /// The database failed; nothing was changed.
    Store,
}

impl FieldError {
    /// The form and API name of the field the error is about; empty when it is about none.
    pub fn field(&self) -> &'static str {
        match self {
            FieldError::TooLong(field, _) => field.key(),
            FieldError::Website => "website",
            FieldError::Orcid => "orcid",
            FieldError::Pin | FieldError::Store => "",
        }
    }
}

impl fmt::Display for FieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FieldError::TooLong(field, max) => {
                let name = field.label();
                write!(f, "{name} is longer than {max} characters. Shorten it.")
            }
            FieldError::Website => f.write_str(
                "Website must be an address that starts with https:// and has no spaces. \
                 Use the full address, for example https://example.org.",
            ),
            FieldError::Orcid => f.write_str(
                "ORCID iD must look like 0000-0002-1825-0097, with a correct last digit. \
                 Copy it from your ORCID record, or leave it empty.",
            ),
            FieldError::Pin => write!(
                f,
                "Pin at most {MAX_PINS} results, each from a repository you own or a project of yours."
            ),
            FieldError::Store => {
                f.write_str("QED could not save this. Nothing was changed. Try again in a moment.")
            }
        }
    }
}

impl std::error::Error for FieldError {}

/// Trim, drop control characters (a newline stays in the biography), and check each field.
pub fn validate(input: &ProfileInput) -> Result<Fields, FieldError> {
    let biography = clean(&input.biography, true);
    let affiliation = clean(&input.affiliation, false);
    let location = clean(&input.location, false);
    for (name, value, max) in [
        (Field::Biography, &biography, 160),
        (Field::Affiliation, &affiliation, 100),
        (Field::Location, &location, 60),
    ] {
        if value.chars().count() > max {
            return Err(FieldError::TooLong(name, max));
        }
    }
    let website = clean(&input.website, false);
    let website = if website.is_empty() {
        None
    } else if website.starts_with("https://")
        && website.len() > "https://".len()
        && !website.chars().any(char::is_whitespace)
    {
        if website.chars().count() > 200 {
            return Err(FieldError::TooLong(Field::Website, 200));
        }
        Some(website)
    } else {
        return Err(FieldError::Website);
    };
    let orcid = clean(&input.orcid, false).to_ascii_uppercase();
    let orcid = if orcid.is_empty() {
        None
    } else if orcid_valid(&orcid) {
        Some(orcid)
    } else {
        return Err(FieldError::Orcid);
    };
    Ok(Fields {
        biography,
        affiliation,
        location,
        website,
        orcid,
        pinned: Vec::new(),
    })
}

/// Bidirectional overrides and isolates: they reorder how a name or address reads.
const BIDI: [char; 9] = [
    '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}',
    '\u{2069}',
];

fn clean(value: &str, newlines: bool) -> String {
    let kept: String = value
        .chars()
        .filter(|c| (newlines && *c == '\n') || !(c.is_control() || BIDI.contains(c)))
        .collect();
    kept.trim().to_string()
}

/// Whether `id` is an ORCID iD: four groups of four, the last character the ISO 7064 MOD 11-2
/// check digit of the first fifteen.
pub fn orcid_valid(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.len() != 19 {
        return false;
    }
    let mut digits = [0u8; 16];
    let mut n = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if [4, 9, 14].contains(&i) {
            if b != b'-' {
                return false;
            }
        } else {
            digits[n] = b;
            n += 1;
        }
    }
    if n != 16 || !digits[..15].iter().all(u8::is_ascii_digit) {
        return false;
    }
    let total = digits[..15]
        .iter()
        .fold(0u32, |t, d| (t + u32::from(d - b'0')) * 2);
    let check = (12 - total % 11) % 11;
    let expected = if check == 10 {
        b'X'
    } else {
        b'0' + check as u8
    };
    digits[15] == expected
}

/// The stored fields of an account.
pub async fn fields(pool: &PgPool, identity: Uuid) -> sqlx::Result<Fields> {
    sqlx::query_as(
        "select biography, affiliation, location, website, orcid, pinned
         from identities where id = $1",
    )
    .bind(identity)
    .fetch_one(pool)
    .await
}

/// Store the text fields. The pins are kept; `set_pins` changes them.
pub async fn save(pool: &PgPool, identity: Uuid, f: &Fields) -> sqlx::Result<()> {
    sqlx::query(
        "update identities set biography = $2, affiliation = $3, location = $4,
                website = $5, orcid = $6 where id = $1",
    )
    .bind(identity)
    .bind(&f.biography)
    .bind(&f.affiliation)
    .bind(&f.location)
    .bind(&f.website)
    .bind(&f.orcid)
    .execute(pool)
    .await?;
    Ok(())
}

const ELIGIBLE_SQL: &str = "select t.id from theorems t join projects p on p.id = t.project_id
         where t.id = any($2)
           and (p.owner_id = $1
                or (p.repo_key like 'github.com/%'
                    and split_part(p.repo_key, '/', 2) in
                        (select login from owner_claims where identity_id = $1)))
           and t.status in ('verified', 'conditional') and t.visibility = 'public'
           and p.visibility = 'public'";

/// The ids among `ids` the account may pin now, in the order given. A result that became private,
/// changed status or lost its owner claim since it was pinned is not among them.
pub async fn eligible_among(
    pool: &PgPool,
    identity: Uuid,
    ids: &[Uuid],
) -> sqlx::Result<Vec<Uuid>> {
    let ok: Vec<Uuid> = sqlx::query_scalar(ELIGIBLE_SQL)
        .bind(identity)
        .bind(ids)
        .fetch_all(pool)
        .await?;
    Ok(ids.iter().copied().filter(|i| ok.contains(i)).collect())
}

/// The account's pins that are still eligible, in order. Readers of pins use this, not the
/// stored array.
pub async fn eligible_pins(pool: &PgPool, identity: Uuid) -> sqlx::Result<Vec<Uuid>> {
    let stored = fields(pool, identity).await?.pinned;
    eligible_among(pool, identity, &stored).await
}

/// Pin results, in order. Each must be listed and public, and belong to the account: its project's repository is owned by a
/// GitHub login the account claimed, or the project is the account's own. A result pinned before
/// that is no longer eligible is dropped without an error; a new one that is not eligible is refused.
/// The check and the update run in one transaction on the locked row.
pub async fn set_pins(pool: &PgPool, identity: Uuid, ids: &[Uuid]) -> Result<(), FieldError> {
    let mut unique: Vec<Uuid> = Vec::with_capacity(ids.len());
    for id in ids {
        if !unique.contains(id) {
            unique.push(*id);
        }
    }
    if unique.len() > MAX_PINS {
        return Err(FieldError::Pin);
    }
    let mut tx = pool.begin().await.map_err(store_error)?;
    let previous: Vec<Uuid> =
        sqlx::query_scalar("select pinned from identities where id = $1 for update")
            .bind(identity)
            .fetch_one(&mut *tx)
            .await
            .map_err(store_error)?;
    let ok: Vec<Uuid> = sqlx::query_scalar(ELIGIBLE_SQL)
        .bind(identity)
        .bind(&unique)
        .fetch_all(&mut *tx)
        .await
        .map_err(store_error)?;
    let mut keep = Vec::with_capacity(unique.len());
    for id in unique {
        if ok.contains(&id) {
            keep.push(id);
        } else if !previous.contains(&id) {
            return Err(FieldError::Pin);
        }
    }
    sqlx::query("update identities set pinned = $2 where id = $1")
        .bind(identity)
        .bind(&keep)
        .execute(&mut *tx)
        .await
        .map_err(store_error)?;
    tx.commit().await.map_err(store_error)?;
    Ok(())
}

/// A result an account may pin.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Pinnable {
    pub id: Uuid,
    pub name: String,
    /// The project's slug.
    pub project: String,
    /// How many listed results use it.
    pub used_by: i64,
}

/// The same results `set_pins` accepts, by use, most used first, `limit` from `offset`, and how
/// many there are.
pub async fn pinnable(
    pool: &PgPool,
    identity: Uuid,
    limit: i64,
    offset: i64,
) -> sqlx::Result<(Vec<Pinnable>, i64)> {
    let from = "from theorems t join projects p on p.id = t.project_id";
    let eligible = "where (p.owner_id = $1
                or (p.repo_key like 'github.com/%'
                    and split_part(p.repo_key, '/', 2) in
                        (select login from owner_claims where identity_id = $1)))
           and t.status in ('verified', 'conditional') and t.visibility = 'public'
           and p.visibility = 'public'";
    let total: i64 = sqlx::query_scalar(&format!("select count(*) {from} {eligible}"))
        .bind(identity)
        .fetch_one(pool)
        .await?;
    let rows = sqlx::query_as(&format!(
        "select t.id, t.name, p.slug as project, coalesce(u.used_by, 0)::int8 as used_by
         {from} left join web_usage_stats u on u.name = t.name {eligible}
         order by used_by desc, t.name, t.id limit $2 offset $3"
    ))
    .bind(identity)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await?;
    Ok((rows, total))
}

fn store_error(e: sqlx::Error) -> FieldError {
    tracing::error!(error = %e, "could not save the pinned results of a profile");
    FieldError::Store
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(biography: &str, website: &str) -> ProfileInput {
        ProfileInput {
            biography: biography.into(),
            website: website.into(),
            ..ProfileInput::default()
        }
    }

    #[test]
    fn orcid_check_digit() {
        assert!(orcid_valid("0000-0002-1825-0097"));
        assert!(!orcid_valid("0000-0002-1825-0098"));
        assert!(orcid_valid("0000-0002-9079-593X"));
        assert!(!orcid_valid("0000000218250097"));
        assert!(!orcid_valid("0000-0002-1825-009"));
        for bad in [
            "",
            "0000-0002-1825-00-7",
            "0000-0002-1825-----",
            "XXXX-0002-1825-0097",
            "00000000000000000000",
            "0000-0002-1825-0097-",
            "٠٠٠٠-٠٠٠٢-١٨٢٥-٠٠٩٧",
            "0000-0002-1825-009é",
        ] {
            assert!(!orcid_valid(bad), "{bad}");
        }
    }

    #[test]
    fn a_long_biography_is_refused_with_its_limit() {
        let long = "a".repeat(161);
        assert_eq!(
            validate(&input(&long, "")).unwrap_err(),
            FieldError::TooLong(Field::Biography, 160)
        );
        assert!(validate(&input(&"a".repeat(160), "")).is_ok());
    }

    #[test]
    fn websites_are_https_only() {
        for bad in [
            "http://x.org",
            "javascript:alert(1)",
            "https://",
            "https://a b",
        ] {
            assert_eq!(
                validate(&input("", bad)).unwrap_err(),
                FieldError::Website,
                "{bad}"
            );
        }
        let ok = validate(&input("", " https://x.org/me ")).unwrap();
        assert_eq!(ok.website.as_deref(), Some("https://x.org/me"));
        assert_eq!(validate(&input("", "  ")).unwrap().website, None);
    }

    #[test]
    fn markup_stays_literal_and_controls_go() {
        let f = validate(&input("  <script>alert(1)</script>\u{7}\nline two ", "")).unwrap();
        assert_eq!(f.biography, "<script>alert(1)</script>\nline two");
        let f = validate(&ProfileInput {
            location: "Ber\nlin\u{0}".into(),
            orcid: " 0000-0002-9079-593x ".into(),
            ..ProfileInput::default()
        })
        .unwrap();
        assert_eq!(f.location, "Berlin");
        assert_eq!(f.orcid.as_deref(), Some("0000-0002-9079-593X"));
        let f = validate(&input("a\u{202E}b\u{2066}c\u{85}d", "")).unwrap();
        assert_eq!(f.biography, "abcd");
    }

    #[test]
    fn a_wrong_orcid_is_refused() {
        let bad = ProfileInput {
            orcid: "0000-0002-1825-0098".into(),
            ..ProfileInput::default()
        };
        assert_eq!(validate(&bad).unwrap_err(), FieldError::Orcid);
    }

    #[tokio::test]
    async fn pins_must_belong_to_the_account() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let me: Uuid = sqlx::query_scalar(
            "insert into identities (kind, handle, display_name)
             values ('person', 'qed:pinner', 'Pinner') returning id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'repository')")
            .execute(&pool)
            .await
            .unwrap();
        let mut mine = Vec::new();
        for (slug, key, owner) in [
            ("a", "github.com/pinner-org/a", None),
            ("b", "github.com/someone-else/b", None),
            ("c", "native/c", Some(me)),
        ] {
            let project: Uuid = sqlx::query_scalar(
                "insert into projects (slug, source_id, name, repo_key, owner_id)
                 values ($1, 's', $1, $2, $3) returning id",
            )
            .bind(slug)
            .bind(key)
            .bind(owner)
            .fetch_one(&pool)
            .await
            .unwrap();
            let theorem: Uuid = sqlx::query_scalar(
                "insert into theorems (project_id, name, slug, status)
                 values ($1, 't', $2 || '/t', 'verified') returning id",
            )
            .bind(project)
            .bind(slug)
            .fetch_one(&pool)
            .await
            .unwrap();
            mine.push(theorem);
        }
        sqlx::query("insert into owner_claims (login, identity_id, github_id) values ('pinner-org', $1, '1')")
            .bind(me)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(set_pins(&pool, me, &[mine[1]]).await, Err(FieldError::Pin));
        assert_eq!(
            set_pins(&pool, me, &[Uuid::new_v4()]).await,
            Err(FieldError::Pin)
        );
        set_pins(&pool, me, &[mine[2], mine[0], mine[2]])
            .await
            .unwrap();
        assert_eq!(
            fields(&pool, me).await.unwrap().pinned,
            vec![mine[2], mine[0]]
        );
        // A result that is not listed or not public is refused when it is new.
        set_pins(&pool, me, &[mine[2]]).await.unwrap();
        sqlx::query("update theorems set status = 'pending' where id = $1")
            .bind(mine[0])
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(set_pins(&pool, me, &[mine[0]]).await, Err(FieldError::Pin));
        sqlx::query(
            "update theorems set status = 'verified', visibility = 'private' where id = $1",
        )
        .bind(mine[0])
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(set_pins(&pool, me, &[mine[0]]).await, Err(FieldError::Pin));
        sqlx::query("update theorems set visibility = 'public' where id = $1")
            .bind(mine[0])
            .execute(&pool)
            .await
            .unwrap();
        set_pins(&pool, me, &[mine[2], mine[0]]).await.unwrap();
        let seven = vec![mine[0]; 1]
            .into_iter()
            .chain((0..6).map(|_| Uuid::new_v4()))
            .collect::<Vec<_>>();
        assert_eq!(set_pins(&pool, me, &seven).await, Err(FieldError::Pin));
        let f = validate(&input("Hello", "https://x.org")).unwrap();
        save(&pool, me, &f).await.unwrap();
        let saved = fields(&pool, me).await.unwrap();
        assert_eq!(saved.biography, "Hello");
        assert_eq!(saved.pinned, vec![mine[2], mine[0]]);

        // A pin that stopped being eligible does not lock the editor.
        sqlx::query("update theorems set visibility = 'private' where id = $1")
            .bind(mine[0])
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(eligible_pins(&pool, me).await.unwrap(), vec![mine[2]]);
        assert_eq!(
            eligible_among(&pool, me, &[mine[0], mine[2]])
                .await
                .unwrap(),
            vec![mine[2]]
        );
        // A re-save of what the page showed, with the private one still in the list.
        set_pins(&pool, me, &[mine[2], mine[0]]).await.unwrap();
        assert_eq!(fields(&pool, me).await.unwrap().pinned, vec![mine[2]]);
        // A change, with the private one stored again and then left out.
        sqlx::query("update identities set pinned = $2 where id = $1")
            .bind(me)
            .bind(vec![mine[0], mine[2]])
            .execute(&pool)
            .await
            .unwrap();
        set_pins(&pool, me, &[mine[2]]).await.unwrap();
        assert_eq!(fields(&pool, me).await.unwrap().pinned, vec![mine[2]]);
        // It is still refused as a new pin.
        assert_eq!(
            set_pins(&pool, me, &[mine[2], mine[0]]).await,
            Err(FieldError::Pin)
        );
    }
}
