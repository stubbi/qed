use qed_verify::delta::{DeltaRequest, InMemoryRegistry, Outcome, read};
use std::path::PathBuf;
#[test]
fn replay() {
    let table = PathBuf::from(std::env::var("QED_GATE_TABLE").unwrap());
    let root = PathBuf::from(std::env::var("REPLAY_ROOT").unwrap());
    let hash="f9f1ddd2fb148c85488fd707b68a21b0a413949e97f6e988e08ea546847703fc";
    qed_verify::name_table::check_sha256(&table,hash).unwrap();
    let header=qed_verify::name_table::Table::open(&table).unwrap().header;
    let mut accepted=0;
    for i in 0..2000 {
        let req=DeltaRequest{
            export:root.join(format!("{i}.delta")),table:table.clone(),name_table_sha256:hash.into(),
            image:header.image.clone(),environment:"v4.33.1-fc-9097e2f9".into(),
            lean_version:header.lean.version.clone(),lean_githash:header.lean.githash.clone(),
            canonical_out:Some(root.join(format!("{i}.canon"))),entries_out:None,
            registry_imports:Default::default(),registry:vec![],namespace:Default::default(),statements:vec![],target:None
        };
        let outcome=read(&req,&InMemoryRegistry::default());
        match &outcome {
            Outcome::Read(r) => {assert!(r.canonical.declarations>0); accepted+=1;}
            Outcome::Refused(r) => if i==261 || i==773 {assert_eq!(r.code,"export_malformed");println!("{i}: {}",r.message);},
            Outcome::Fault{message}=>panic!("{i}: {message}"),
        }
        std::fs::write(root.join(format!("{i}.json")),serde_json::to_vec(&outcome).unwrap()).unwrap();
    }
    println!("Candidate reader accepted {accepted}");
    assert!(accepted > 0);
}
