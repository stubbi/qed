//! Retrieval benchmarks for QED's registry search: a Lean corpus loaded into an empty QED
//! database as the worker would list it, queries with known answers sent through the search code
//! the site, the API and the MCP server use, and recall and MRR reported per query style. The
//! premise sets ask, for a theorem's statement, for the theorems its proof cites.
//! `docs/research/search-evaluation.md` says how to run it and what the numbers were.

pub mod conclusion;
pub mod corpus;
pub mod load;
pub mod metrics;
pub mod premises;
pub mod run;
pub mod sets;
pub mod sugar;
