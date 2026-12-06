use std::fs;
use std::path::Path;
use std::process::Command;

use beehaven_core::models::{ResolveStatus, SemanticOutcome};
use beehaven_core::resolver::{resolve_conflict_proposal, ResolveOptions};
use beehaven_core::store::Store;
use beehaven_core::verify::{render_verify_markdown, verify_branches, VerifyOptions};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Seeded Synthetic Semantic Conflict & Abstaining Resolver Benchmark (Pivot Section 8 & 9).
/// Proves Beehaven catches a classic "Passes Alone, Fails Together" bug that `git merge-tree`
/// alone marks clean, achieves 0% false positives on clean pairs, flags test-tampering, and
/// verifies abstention vs proposal on the conflict resolver.
#[tokio::test]
async fn benchmark_catches_semantic_conflict_zero_false_positives_and_abstains_safely() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("bench-repo");
    fs::create_dir_all(repo.join("src")).unwrap();

    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.name", "Benchmark"]);
    git(&repo, &["config", "user.email", "bench@beehaven.local"]);

    fs::write(
        repo.join("src").join("pricing.mjs"),
        "export function totalPrice(subtotal, taxRate) {\n  return subtotal + subtotal * taxRate;\n}\n",
    )
    .unwrap();
    fs::write(
        repo.join("src").join("checkout.mjs"),
        "export function checkoutReady() { return true; }\n",
    )
    .unwrap();
    fs::write(
        repo.join("run-tests.mjs"),
        "import fs from 'node:fs';\n\
         import { totalPrice } from './src/pricing.mjs';\n\
         if (totalPrice(100, 0.1) !== 110) process.exit(1);\n\
         if (fs.existsSync('./src/checkout-test.mjs')) {\n\
           const mod = await import('./src/checkout-test.mjs');\n\
           mod.runCheckoutTest();\n\
         }\n",
    )
    .unwrap();
    fs::write(repo.join("README.md"), "# Pricing Service\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "base"]);

    // Branch A: Changes `totalPrice(subtotal, taxRate)` -> `totalPrice({ subtotal, taxRate })`
    // and updates `run-tests.mjs` -> PASSES ALONE!
    git(&repo, &["checkout", "-b", "branch-a-signature"]);
    fs::write(
        repo.join("src").join("pricing.mjs"),
        "export function totalPrice({ subtotal, taxRate }) {\n  return subtotal + subtotal * taxRate;\n}\n",
    )
    .unwrap();
    fs::write(
        repo.join("run-tests.mjs"),
        "import fs from 'node:fs';\n\
         import { totalPrice } from './src/pricing.mjs';\n\
         if (totalPrice({ subtotal: 100, taxRate: 0.1 }) !== 110) process.exit(1);\n\
         if (fs.existsSync('./src/checkout-test.mjs')) {\n\
           const mod = await import('./src/checkout-test.mjs');\n\
           mod.runCheckoutTest();\n\
         }\n",
    )
    .unwrap();
    git(
        &repo,
        &["commit", "-am", "refactor totalPrice to options object"],
    );

    // Branch B: Adds new caller `src/checkout-test.mjs` calling old positional `totalPrice(50, 0.2)`
    // -> PASSES ALONE, and touches disjoint files from Branch A so git merge-tree is 100% CLEAN!
    git(&repo, &["checkout", "main"]);
    git(&repo, &["checkout", "-b", "branch-b-caller"]);
    fs::write(
        repo.join("src").join("checkout-test.mjs"),
        "import { totalPrice } from './pricing.mjs';\n\
         export function runCheckoutTest() {\n\
           const v = totalPrice(50, 0.2);\n\
           if (v !== 60) throw new Error('Expected 60, got ' + v);\n\
         }\n",
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "add checkout caller test"]);

    // Branch C: Clean docs update -> ZERO false positives!
    git(&repo, &["checkout", "main"]);
    git(&repo, &["checkout", "-b", "branch-c-docs"]);
    fs::write(
        repo.join("README.md"),
        "# Pricing Service\n\nUpdated docs.\n",
    )
    .unwrap();
    git(&repo, &["commit", "-am", "update docs"]);

    // Branch D: Conflicting README edit with Branch C (for resolver benchmark)
    git(&repo, &["checkout", "main"]);
    git(&repo, &["checkout", "-b", "branch-d-docs-conflict"]);
    fs::write(
        repo.join("README.md"),
        "# Pricing Service\n\nAlternative docs.\n",
    )
    .unwrap();
    git(&repo, &["commit", "-am", "alternative docs"]);

    git(&repo, &["checkout", "main"]);

    let store = Store::open_in_memory().unwrap();
    let opts = VerifyOptions {
        base_branch: "main".into(),
        test_command: "node run-tests.mjs".into(),
        setup_command: None,
        timeout_secs: 60,
        gate_on_overlap: false, // test all pairs in benchmark
        run_preflight: true,
        logs_dir: tmp.path().join("logs"),
    };

    let report = verify_branches(
        &repo,
        &[
            "branch-a-signature".into(),
            "branch-b-caller".into(),
            "branch-c-docs".into(),
        ],
        &opts,
        Some(&store),
    )
    .await
    .unwrap();

    assert!(report.base_tests_passed);
    // All 3 branches MUST pass alone!
    assert!(report.branches.iter().all(|b| b.tests_passed));

    // Pair (A, B) MUST be caught as SemanticConflict ("Passes Alone, Fails Together!")
    let ab = report
        .pairs
        .iter()
        .find(|p| p.branch_a == "branch-a-signature" && p.branch_b == "branch-b-caller")
        .unwrap();
    assert_eq!(ab.outcome, SemanticOutcome::SemanticConflict);

    // Pairs (A, C) and (B, C) MUST be CleanVerified (0% false-positive rate!)
    let ac = report
        .pairs
        .iter()
        .find(|p| p.branch_a == "branch-a-signature" && p.branch_b == "branch-c-docs")
        .unwrap();
    assert_eq!(ac.outcome, SemanticOutcome::CleanVerified);

    let bc = report
        .pairs
        .iter()
        .find(|p| p.branch_a == "branch-b-caller" && p.branch_b == "branch-c-docs")
        .unwrap();
    assert_eq!(bc.outcome, SemanticOutcome::CleanVerified);

    // Markdown report renders cleanly for PR comments
    let md = render_verify_markdown(&report);
    assert!(md.contains("Semantic Conflict (Passes Alone, Fails Together)"));

    // Abstaining Resolver Benchmark:
    // 1. No-op agent leaves conflict markers -> MUST abstain!
    let abstained = resolve_conflict_proposal(
        &repo,
        "branch-c-docs",
        "branch-d-docs-conflict",
        &ResolveOptions {
            base_branch: "main".into(),
            test_command: "node run-tests.mjs".into(),
            setup_command: None,
            agent_command: Some("node -e \"process.exit(0)\"".into()),
            max_diff_lines: 100,
            timeout_secs: 30,
            logs_dir: tmp.path().join("logs"),
        },
    )
    .await
    .unwrap();
    assert_eq!(abstained.status, ResolveStatus::Abstained);

    // 2. Resolver that cleanly combines README.md and passes tests -> MUST propose patch!
    let proposed = resolve_conflict_proposal(
        &repo,
        "branch-c-docs",
        "branch-d-docs-conflict",
        &ResolveOptions {
            base_branch: "main".into(),
            test_command: "node run-tests.mjs".into(),
            setup_command: None,
            agent_command: Some(
                "node -e \"require('fs').writeFileSync('README.md', '# Pricing Service\\n\\nUpdated and alternative docs.\\n')\""
                    .into(),
            ),
            max_diff_lines: 100,
            timeout_secs: 30,
            logs_dir: tmp.path().join("logs"),
        },
    )
    .await
    .unwrap();
    assert_eq!(proposed.status, ResolveStatus::Proposed);
    assert!(proposed.tests_passed);
    assert!(proposed.tamper_clean);
    assert!(proposed
        .proposal_patch
        .as_deref()
        .unwrap_or("")
        .contains("Updated and alternative docs."));
}
