//! Open-weight models a runner can serve locally, and whether this machine can hold one.
//!
//! A model shares the runner's memory with its sandboxes, so the decision is made from the machine's live free
//! memory: the UI offers the best model that fits and the control plane refuses one that would exhaust the VM. The
//! numbers below are the model's Q4 weights plus its KV cache at the context the runner asks for, so they describe
//! what Ollama keeps resident once the model is loaded.
use serde::{Deserialize, Serialize};

/// What the model runtime (Ollama's process, its scratch and the prompt) holds beyond the weights and KV cache.
const RUNTIME_MB: u64 = 256;
/// Memory kept free for the machine itself (kernel, sshd, Docker, the control plane): a tenth, at least 384 MB.
const RESERVE_DIVISOR: u64 = 10;
const RESERVE_MIN_MB: u64 = 384;

/// An open-weight model the runner can pull and serve through one shared model container.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Offer {
    /// The Ollama tag, e.g. `qwen2.5-coder:7b`.
    pub id: &'static str,
    /// The family as a person reads it, e.g. `Qwen2.5 Coder`.
    pub family: &'static str,
    /// Parameters in billions, shown next to the name.
    pub params_b: f32,
    /// Q4 weights on disk, which is also what the model holds while it runs.
    pub weights_mb: u64,
    /// KV cache at `context`, the window the runner asks Ollama for.
    pub kv_mb: u64,
    pub context: u64,
    /// How good it is at multi-file coding and automation, 1..=5.
    pub tier: u8,
    /// One line on what to expect from it.
    pub note: &'static str,
}

/// The catalog, smallest to largest. Sizes are Q4_K_M weights and a KV cache at the listed context.
pub const CATALOG: &[Offer] = &[
    Offer {
        id: "qwen2.5-coder:0.5b",
        family: "Qwen2.5 Coder",
        params_b: 0.5,
        weights_mb: 400,
        kv_mb: 60,
        context: 32_768,
        tier: 1,
        note: "Quick edits and single-file fixes on the smallest machines.",
    },
    Offer {
        id: "qwen2.5-coder:1.5b",
        family: "Qwen2.5 Coder",
        params_b: 1.5,
        weights_mb: 1_050,
        kv_mb: 140,
        context: 32_768,
        tier: 2,
        note: "Small repairs and scripts; it loses the thread on larger changes.",
    },
    Offer {
        id: "qwen2.5-coder:3b",
        family: "Qwen2.5 Coder",
        params_b: 3.0,
        weights_mb: 1_900,
        kv_mb: 240,
        context: 32_768,
        tier: 3,
        note: "Everyday edits and small features on a modest server.",
    },
    Offer {
        id: "llama3.2:3b",
        family: "Llama 3.2",
        params_b: 3.0,
        weights_mb: 2_000,
        kv_mb: 300,
        context: 131_072,
        tier: 2,
        note: "A long context for reading whole files; weaker at code than the coders.",
    },
    Offer {
        id: "qwen3:4b",
        family: "Qwen3",
        params_b: 4.0,
        weights_mb: 2_500,
        kv_mb: 300,
        context: 32_768,
        tier: 3,
        note: "The largest that fits a 4 GB server with room to spare.",
    },
    Offer {
        id: "qwen2.5-coder:7b",
        family: "Qwen2.5 Coder",
        params_b: 7.0,
        weights_mb: 4_450,
        kv_mb: 600,
        context: 32_768,
        tier: 4,
        note: "Multi-file changes and automations on an 8 GB server.",
    },
    Offer {
        id: "llama3.1:8b",
        family: "Llama 3.1",
        params_b: 8.0,
        weights_mb: 4_700,
        kv_mb: 650,
        context: 131_072,
        tier: 3,
        note: "A long context for research; a step behind the coders on edits.",
    },
    Offer {
        id: "gemma2:9b",
        family: "Gemma 2",
        params_b: 9.0,
        weights_mb: 5_200,
        kv_mb: 600,
        context: 8_192,
        tier: 3,
        note: "Solid reasoning in a short window, for focused tasks.",
    },
    Offer {
        id: "deepseek-coder-v2:16b",
        family: "DeepSeek Coder V2",
        params_b: 16.0,
        weights_mb: 8_600,
        kv_mb: 500,
        context: 163_840,
        tier: 4,
        note: "A sparse model: strong code with a long context, modest memory.",
    },
    Offer {
        id: "qwen2.5-coder:14b",
        family: "Qwen2.5 Coder",
        params_b: 14.0,
        weights_mb: 8_600,
        kv_mb: 1_100,
        context: 32_768,
        tier: 5,
        note: "Architectural changes and ambitious automations on a 16 GB server.",
    },
    Offer {
        id: "phi4:14b",
        family: "Phi-4",
        params_b: 14.0,
        weights_mb: 8_900,
        kv_mb: 900,
        context: 16_384,
        tier: 4,
        note: "Strong reasoning and math; a shorter coding context.",
    },
    Offer {
        id: "qwen2.5-coder:32b",
        family: "Qwen2.5 Coder",
        params_b: 32.0,
        weights_mb: 19_500,
        kv_mb: 2_200,
        context: 32_768,
        tier: 5,
        note: "The strongest here, for a 32 GB server and large refactors.",
    },
];

/// How one offer stands against a machine; the shape the app shows in the local-model picker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fit {
    pub id: String,
    pub family: String,
    pub params_b: f32,
    pub tier: u8,
    pub note: String,
    /// Memory the model holds once loaded: weights, KV cache and runtime.
    pub needs_mb: u64,
    /// What the machine can spare for a model right now.
    pub available_mb: u64,
    /// Memory left for the rest of the machine after the model loads; 0 when it does not fit.
    pub free_after_mb: u64,
    pub fits: bool,
}

impl Fit {
    /// Why it does not fit, in one sentence; empty when it does.
    pub fn reason(&self) -> String {
        if self.fits {
            return String::new();
        }
        format!(
            "{} needs about {}, and this server can spare {}. Stop some threads or pick a smaller model.",
            self.family,
            gb(self.needs_mb),
            gb(self.available_mb)
        )
    }
}

/// Memory kept free for the machine itself.
pub fn reserve_mb(total_mb: u64) -> u64 {
    (total_mb / RESERVE_DIVISOR).max(RESERVE_MIN_MB)
}

/// What a machine with `total_mb` of memory and `free_mb` available can give a model. Free memory already excludes
/// what the running sandboxes hold, so this falls as threads work. `free_mb` 0 means "unknown": the whole machine is
/// assumed free, and `reserve_mb` still keeps the system's share back.
pub fn available_mb(total_mb: u64, free_mb: u64) -> u64 {
    let free = if free_mb == 0 { total_mb } else { free_mb.min(total_mb) };
    free.saturating_sub(reserve_mb(total_mb))
}

/// Memory a model holds once loaded.
pub fn needs_mb(offer: &Offer) -> u64 {
    offer.weights_mb + offer.kv_mb + RUNTIME_MB
}

/// How `offer` stands against the machine.
pub fn fit(offer: &Offer, total_mb: u64, free_mb: u64) -> Fit {
    let available_mb = available_mb(total_mb, free_mb);
    let needs_mb = needs_mb(offer);
    let fits = needs_mb <= available_mb;
    Fit {
        id: offer.id.to_string(),
        family: offer.family.to_string(),
        params_b: offer.params_b,
        tier: offer.tier,
        note: offer.note.to_string(),
        needs_mb,
        available_mb,
        free_after_mb: if fits { available_mb - needs_mb } else { 0 },
        fits,
    }
}

/// Every offer for a machine: the ones that fit first, strongest first, then the rest, smallest first, so the
/// list reads as a recommendation followed by what a bigger machine would unlock.
pub fn plan(total_mb: u64, free_mb: u64) -> Vec<Fit> {
    let mut fits: Vec<Fit> = Vec::new();
    let mut rest: Vec<Fit> = Vec::new();
    for offer in CATALOG {
        let f = fit(offer, total_mb, free_mb);
        if f.fits { fits.push(f) } else { rest.push(f) }
    }
    fits.sort_by(|a, b| b.tier.cmp(&a.tier).then(b.needs_mb.cmp(&a.needs_mb)));
    rest.sort_by_key(|a| a.needs_mb);
    fits.extend(rest);
    fits
}

/// The best model that fits this machine, or `None` when nothing does.
pub fn recommended(total_mb: u64, free_mb: u64) -> Option<Fit> {
    plan(total_mb, free_mb).into_iter().find(|f| f.fits)
}

pub fn find(id: &str) -> Option<&'static Offer> {
    CATALOG.iter().find(|o| o.id == id)
}

/// Whether `id` may be provisioned now. The control plane calls this before every pull, so a model that would
/// exhaust the VM is never installed.
pub fn check(total_mb: u64, free_mb: u64, id: &str) -> Result<Fit, String> {
    let offer = find(id).ok_or_else(|| format!("unknown local model {id:?}"))?;
    let fit = fit(offer, total_mb, free_mb);
    if fit.fits { Ok(fit) } else { Err(fit.reason()) }
}

/// "5.3 GB", "900 MB".
pub fn gb(mb: u64) -> String {
    if mb >= 1_000 {
        let gb = mb as f64 / 1_000.0;
        let text = format!("{gb:.1}");
        let text = text.trim_end_matches('0').trim_end_matches('.');
        format!("{text} GB")
    } else {
        format!("{mb} MB")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A "4 GB" VM reports about 3.8 GB, and around 3.5 GB available when idle.
    const VM4_TOTAL: u64 = 3_800;
    const VM4_FREE: u64 = 3_500;

    #[test]
    fn a_four_gigabyte_vm_suggests_the_4b_and_refuses_the_7b() {
        let best = recommended(VM4_TOTAL, VM4_FREE).expect("a 4 GB VM can hold something");
        assert_eq!(best.id, "qwen3:4b", "{best:?}");
        assert!(best.free_after_mb > 0);
        let err = check(VM4_TOTAL, VM4_FREE, "qwen2.5-coder:7b").unwrap_err();
        assert!(err.contains("can spare"), "{err}");
        assert!(check(VM4_TOTAL, VM4_FREE, "qwen2.5-coder:3b").is_ok());
    }

    #[test]
    fn a_tiny_vm_fits_only_the_smallest() {
        let plan = plan(2_048, 1_400);
        let fitting: Vec<&str> = plan.iter().filter(|f| f.fits).map(|f| f.id.as_str()).collect();
        assert_eq!(fitting, ["qwen2.5-coder:0.5b"], "{plan:?}");
        assert!(check(2_048, 1_400, "qwen2.5-coder:1.5b").is_err());
    }

    #[test]
    fn a_machine_with_almost_nothing_spare_fits_no_model() {
        assert!(recommended(1_000, 800).is_none());
    }

    #[test]
    fn a_bigger_machine_unlocks_bigger_models() {
        assert_eq!(recommended(8_192, 7_500).unwrap().id, "qwen2.5-coder:7b");
        assert_eq!(recommended(16_384, 15_000).unwrap().id, "qwen2.5-coder:14b");
        assert_eq!(recommended(32_768, 30_000).unwrap().id, "qwen2.5-coder:32b");
    }

    #[test]
    fn the_plan_puts_the_recommendation_first_and_the_rest_smallest_first() {
        let plan = plan(VM4_TOTAL, VM4_FREE);
        assert_eq!(plan[0].id, "qwen3:4b");
        assert!(plan[0].fits && plan.iter().filter(|f| f.fits).all(|f| f.tier <= plan[0].tier));
        let first_rest = plan.iter().position(|f| !f.fits).expect("some models do not fit");
        assert!(plan[first_rest..].windows(2).all(|w| w[0].needs_mb <= w[1].needs_mb));
    }

    #[test]
    fn provision_is_refused_when_threads_leave_no_room() {
        // The same 4 GB server, now with sandboxes using most of it.
        assert!(recommended(VM4_TOTAL, 1_000).is_none());
        let err = check(VM4_TOTAL, 1_000, "qwen3:4b").unwrap_err();
        assert!(err.contains("Qwen3") && err.contains("Stop some threads"), "{err}");
    }

    #[test]
    fn unknown_free_memory_falls_back_to_the_whole_machine() {
        assert_eq!(available_mb(VM4_TOTAL, 0), VM4_TOTAL - reserve_mb(VM4_TOTAL));
        assert_eq!(available_mb(0, 0), 0);
        assert_eq!(reserve_mb(3_800), 384);
        assert_eq!(reserve_mb(32_768), 3_276);
    }

    #[test]
    fn unknown_ids_are_rejected() {
        assert!(check(VM4_TOTAL, VM4_FREE, "gpt-4").unwrap_err().contains("unknown"));
    }

    #[test]
    fn sizes_read_like_a_person_wrote_them() {
        assert_eq!(gb(900), "900 MB");
        assert_eq!(gb(5_000), "5 GB");
        assert_eq!(gb(5_306), "5.3 GB");
        assert_eq!(gb(19_956), "20 GB");
    }
}
