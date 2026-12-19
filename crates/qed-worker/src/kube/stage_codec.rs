//! Trusted per-run staging codec choice.

use qed_verify::wire::Codec;

pub(super) fn choose(default: Codec, enabled: bool, selected: bool) -> anyhow::Result<Codec> {
    anyhow::ensure!(
        !enabled || default == Codec::Raw,
        "QED_STAGE_CODEC_CANARY requires the global staging codec to be raw"
    );
    if selected {
        anyhow::ensure!(
            enabled,
            "the run selected a staging codec canary that is not enabled"
        );
        Ok(Codec::Gzip1)
    } else {
        Ok(default)
    }
}

pub(super) fn check_fixed(existing: Codec, requested: Codec) -> anyhow::Result<()> {
    anyhow::ensure!(
        existing == requested,
        "a run's staging codec cannot change from {existing:?} to {requested:?}"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_enabled_selected_run_uses_the_new_codec() {
        assert_eq!(choose(Codec::Raw, false, false).unwrap(), Codec::Raw);
        assert_eq!(choose(Codec::Raw, true, false).unwrap(), Codec::Raw);
        assert_eq!(choose(Codec::Raw, true, true).unwrap(), Codec::Gzip1);
        assert!(choose(Codec::Raw, false, true).is_err());
        assert!(choose(Codec::Gzip1, true, false).is_err());
        assert!(choose(Codec::Gzip1, true, true).is_err());
        // Preserve the earlier explicitly configured global codec when the canary is absent.
        assert_eq!(choose(Codec::Gzip1, false, false).unwrap(), Codec::Gzip1);
        assert!(choose(Codec::Gzip1, false, true).is_err());
    }

    #[test]
    fn one_run_cannot_change_codec_even_between_retries() {
        for codec in [Codec::Raw, Codec::Gzip1] {
            assert!(check_fixed(codec, codec).is_ok());
        }
        assert!(check_fixed(Codec::Raw, Codec::Gzip1).is_err());
        assert!(check_fixed(Codec::Gzip1, Codec::Raw).is_err());
    }
}
