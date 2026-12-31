---
name: verify
description: Run the cycling repository's PR gate and its review, then merge. Use before opening or updating a pull request in this repository, whenever a playbook asks for the project verify or driver skill, and to merge.
---

# Verify

Put these steps on the todo list word for word, and keep a step you do not
run there with its reason. This skill is the one home of the procedure;
[dev-setup](../../../docs/dev-setup.md#the-pr-gate) says how `cargo ci` works.

While you edit, `cargo t -E 'package(<crate>)'` runs the tests of the crate
you touch.
`cargo t` alone runs the tests your changes can affect; `cargo t --all` runs
every test. It certifies nothing. `cargo t` and `cargo ci` bound themselves (nextest
kills a test stuck past 180 s), so they need no `timeout` around them and no
`sleep` loop to poll them.

1. Run `/deslop` on the diff against `main` (the `pstack:deslop` skill), then
   `/no-comments` (the `pstack:no-comments` skill) with the reviewers in [the project sheet](../../../.claude/pstack-models.md). An agent whose
   brief forbids subagents stops here and says so in its report; the
   coordinator runs this step on the diff.
2. Commit, push, and run `cargo ci`. It refuses a dirty tree, runs the
   firmware build, every Rust test, clippy and rustfmt and the Trouble Host
   tests at once, and posts the `ci` commit status on HEAD. Fix a failure,
   commit, push and run it again; a commit you did not push gets no status.
3. Open the pull request ready, not draft, and paste the timing table
   `cargo ci` printed into its Verification section.
4. Run both project reviewers in parallel on the PR's diff against its base. Fix the
   real findings they report, then run step 2 again. Style findings get no
   second round.
5. Merge with `gh pr merge <n> --squash` once the PR's head has a green `ci`
   status; branch protection requires it, with the branch up to date with
   main. A stacked PR merges after its parent lands and it is rebased onto
   main.
6. Report each step that ran with its result, and each step you did not run
   with the reason.
