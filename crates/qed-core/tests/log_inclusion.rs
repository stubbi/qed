use qed_core::log::{
    Entry, InclusionError, InclusionTarget, LogSigner, MAX_INCLUSION_SUFFIX, SignedHead,
    entry_sha256, verify_inclusion,
};

fn sha(c: char) -> String {
    c.to_string().repeat(64)
}

fn chain(count: usize) -> Vec<Entry> {
    let mut entries = Vec::new();
    for i in 0..count {
        let digest = qed_core::sha256_hex(format!("ordinary local attestation {i}").as_bytes());
        entries.push(Entry::next(entries.last(), &digest));
    }
    entries
}

fn target(entry: &Entry) -> InclusionTarget {
    InclusionTarget {
        seq: entry.seq,
        attestation_sha256: entry.attestation_sha256.clone(),
        entry_sha256: entry.entry_sha256.clone(),
    }
}

fn head(signer: &LogSigner, entry: &Entry) -> SignedHead {
    signer.sign_head(entry.seq, &entry.entry_sha256)
}

#[test]
fn verifies_exact_singleton_target_at_signed_head_without_genesis_prefix() {
    let signer = LogSigner::generate();
    let entries = chain(5);
    let entry = &entries[4];
    let signed = head(&signer, entry);
    let inclusion = verify_inclusion(
        &signer.verifying_key(),
        &target(entry),
        &entries[4..],
        &signed,
    )
    .unwrap();
    assert_eq!(inclusion.target(), &target(entry));
    assert_eq!(inclusion.head(), &signed);
    assert_eq!(
        inclusion.trusted_key_sha256(),
        qed_core::sha256_hex(signer.verifying_key().as_bytes())
    );
}

#[test]
fn verifies_complete_dense_non_genesis_suffix_to_signed_head() {
    let signer = LogSigner::generate();
    let entries = chain(9);
    let signed = head(&signer, &entries[8]);
    let inclusion = verify_inclusion(
        &signer.verifying_key(),
        &target(&entries[3]),
        &entries[3..],
        &signed,
    )
    .unwrap();
    assert_eq!(inclusion.target(), &target(&entries[3]));
    assert_eq!(inclusion.head(), &signed);
}

#[test]
fn rejects_mismatching_target_attestation_entry_or_sequence() {
    let signer = LogSigner::generate();
    let entries = chain(3);
    let signed = head(&signer, &entries[2]);
    let entry = &entries[1];
    let mut different = target(entry);
    different.attestation_sha256 = sha('a');
    assert_eq!(
        verify_inclusion(&signer.verifying_key(), &different, &entries[1..], &signed),
        Err(InclusionError::Target)
    );
    let mut different = target(entry);
    different.entry_sha256 = sha('a');
    assert_eq!(
        verify_inclusion(&signer.verifying_key(), &different, &entries[1..], &signed),
        Err(InclusionError::Target)
    );
    let mut different = target(entry);
    different.seq = 1;
    assert!(verify_inclusion(&signer.verifying_key(), &different, &entries[1..], &signed).is_err());
}

#[test]
fn later_signed_sequence_without_complete_suffix_is_not_inclusion() {
    let signer = LogSigner::generate();
    let entries = chain(6);
    let signed = head(&signer, &entries[5]);
    let wanted = target(&entries[1]);
    for suffix in [
        vec![],
        entries[1..5].to_vec(),
        vec![entries[1].clone(), entries[5].clone()],
        entries.to_vec(),
    ] {
        assert!(verify_inclusion(&signer.verifying_key(), &wanted, &suffix, &signed).is_err());
    }
    let mut reordered = entries[1..].to_vec();
    reordered.swap(1, 2);
    assert!(verify_inclusion(&signer.verifying_key(), &wanted, &reordered, &signed).is_err());
    let mut repeated = entries[1..].to_vec();
    repeated[2] = repeated[1].clone();
    assert!(verify_inclusion(&signer.verifying_key(), &wanted, &repeated, &signed).is_err());
}

#[test]
fn recomputes_all_entry_checksums_and_links_including_target() {
    let signer = LogSigner::generate();
    let entries = chain(4);
    let wanted = target(&entries[1]);
    let signed = head(&signer, &entries[3]);
    let mut changed = entries[1..].to_vec();
    changed[0].prev = sha('b');
    assert!(verify_inclusion(&signer.verifying_key(), &wanted, &changed, &signed).is_err());
    let mut changed = entries[1..].to_vec();
    changed[1].attestation_sha256 = sha('c');
    assert!(verify_inclusion(&signer.verifying_key(), &wanted, &changed, &signed).is_err());
    let mut changed = entries[1..].to_vec();
    changed[1].entry_sha256 = sha('d');
    assert!(verify_inclusion(&signer.verifying_key(), &wanted, &changed, &signed).is_err());
    let mut changed = entries[1..].to_vec();
    changed[1].prev = sha('e');
    changed[1].entry_sha256 = entry_sha256(
        changed[1].seq,
        &changed[1].prev,
        &changed[1].attestation_sha256,
    );
    assert!(verify_inclusion(&signer.verifying_key(), &wanted, &changed, &signed).is_err());
}

#[test]
fn requires_exact_final_entry_and_signature_under_supplied_key() {
    let signer = LogSigner::generate();
    let entries = chain(4);
    let wanted = target(&entries[1]);
    let signed = head(&signer, &entries[3]);
    let other = LogSigner::generate();
    assert!(verify_inclusion(&other.verifying_key(), &wanted, &entries[1..], &signed).is_err());
    let wrong_head = signer.sign_head(signed.seq, &sha('a'));
    assert!(
        verify_inclusion(&signer.verifying_key(), &wanted, &entries[1..], &wrong_head).is_err()
    );
    let mut malformed = signed.clone();
    malformed.signature.push('\n');
    assert!(verify_inclusion(&signer.verifying_key(), &wanted, &entries[1..], &malformed).is_err());
    let mut malformed = signed.clone();
    malformed.signature = malformed.signature.trim_end_matches('=').into();
    assert!(verify_inclusion(&signer.verifying_key(), &wanted, &entries[1..], &malformed).is_err());
    let mut malformed = signed;
    malformed.key_id = other.key_id();
    assert!(verify_inclusion(&signer.verifying_key(), &wanted, &entries[1..], &malformed).is_err());
}

#[test]
fn canonical_digest_shapes_and_initial_entry_are_required() {
    let signer = LogSigner::generate();
    let entries = chain(1);
    let mut malformed = target(&entries[0]);
    malformed.attestation_sha256 = sha('A');
    assert!(
        verify_inclusion(
            &signer.verifying_key(),
            &malformed,
            &entries,
            &head(&signer, &entries[0])
        )
        .is_err()
    );
    let mut malformed = target(&entries[0]);
    malformed.seq = 0;
    assert!(
        verify_inclusion(
            &signer.verifying_key(),
            &malformed,
            &entries,
            &head(&signer, &entries[0])
        )
        .is_err()
    );
    // A locally signed record is still invalid as entry 1 unless its prior digest is genesis.
    let mut entry = entries[0].clone();
    entry.prev = sha('a');
    entry.entry_sha256 = entry_sha256(entry.seq, &entry.prev, &entry.attestation_sha256);
    assert!(
        verify_inclusion(
            &signer.verifying_key(),
            &target(&entry),
            std::slice::from_ref(&entry),
            &head(&signer, &entry)
        )
        .is_err()
    );
}

#[test]
fn rejects_oversized_suffix_and_impossible_range_before_hashing() {
    let signer = LogSigner::generate();
    let entries = chain(MAX_INCLUSION_SUFFIX + 1);
    let wanted = target(&entries[0]);
    let signed = head(&signer, entries.last().unwrap());
    assert_eq!(
        verify_inclusion(&signer.verifying_key(), &wanted, &entries, &signed),
        Err(InclusionError::Bound)
    );
    let enormous = signer.sign_head(u64::MAX, &sha('a'));
    assert_eq!(
        verify_inclusion(&signer.verifying_key(), &wanted, &entries[..1], &enormous),
        Err(InclusionError::Bound)
    );
}

#[test]
fn valid_suffix_near_u64_limit_does_not_wrap_sequence() {
    let signer = LogSigner::generate();
    let first = Entry {
        seq: u64::MAX - 1,
        prev: sha('a'),
        attestation_sha256: sha('b'),
        entry_sha256: entry_sha256(u64::MAX - 1, &sha('a'), &sha('b')),
    };
    let final_entry = Entry::next(Some(&first), &sha('c'));
    let signed = head(&signer, &final_entry);
    assert!(
        verify_inclusion(
            &signer.verifying_key(),
            &target(&first),
            &[first.clone(), final_entry.clone()],
            &signed
        )
        .is_ok()
    );
    assert!(
        verify_inclusion(
            &signer.verifying_key(),
            &target(&final_entry),
            std::slice::from_ref(&final_entry),
            &signed
        )
        .is_ok()
    );
}

#[test]
fn every_entry_has_canonical_digests_even_under_a_locally_signed_head() {
    let signer = LogSigner::generate();
    let ordinary = chain(1);
    let malformed = Entry::next(ordinary.last(), &sha('A'));
    let signed = head(&signer, &malformed);
    let wanted = target(&ordinary[0]);
    let mut suffix = ordinary;
    suffix.push(malformed);
    assert_eq!(
        verify_inclusion(&signer.verifying_key(), &wanted, &suffix, &signed),
        Err(InclusionError::Identity)
    );
}

#[test]
fn exact_initial_suffix_bound_is_supported() {
    let signer = LogSigner::generate();
    let entries = chain(MAX_INCLUSION_SUFFIX);
    let signed = head(&signer, entries.last().unwrap());
    assert!(
        verify_inclusion(
            &signer.verifying_key(),
            &target(&entries[0]),
            &entries,
            &signed
        )
        .is_ok()
    );
}
