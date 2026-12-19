-- Exact source discovery uses the canonical repository/subdirectory key, immutable
-- commit and exact toolchain digest (including its platform). It is not a latest pointer.
create index registry_package_versions_source on registry_package_versions
    (scope_id,project_key,commit,toolchain_manifest_sha256,manifest_sha256);
