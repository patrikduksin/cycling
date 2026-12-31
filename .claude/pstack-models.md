# pstack model configuration

This project sheet replaces the user sheet. Use Astra for individual roles.
For each panel or review role, run both models in parallel and combine findings.

Use T3 `delegate_task` with these settings.

| Model | Provider | Option |
| --- | --- | --- |
| gpt-6.3-astra | codex | `reasoningEffort=high` |
| gemini-4-neon | antigravity | `thought_level=high` |

feature, refactoring: gpt-6.3-astra @high
mechanical worker: gpt-6.3-astra @high
bug-fix: gpt-6.3-astra @high
perf-issue: gpt-6.3-astra @high
hillclimb: gpt-6.3-astra @high
judgment and prose: gpt-6.3-astra @high
strongest judgment: gemini-4-neon @high
how explorer: gpt-6.3-astra @high
how explainer: gpt-6.3-astra @high
why investigators: gpt-6.3-astra @high
why synthesizer: gemini-4-neon @high
reflect tooling: gpt-6.3-astra @high
reflect judgment, divergent, synthesizer: gpt-6.3-astra @high
arena runners: gpt-6.3-astra @high, gemini-4-neon @high
arena cross-judge pool: gpt-6.3-astra @high, gemini-4-neon @high
swarm workers: gpt-6.3-astra @high
architect runners: gpt-6.3-astra @high, gemini-4-neon @high
interrogate reviewers: gpt-6.3-astra @high, gemini-4-neon @high
thermos reviewers: gpt-6.3-astra @high, gemini-4-neon @high
no-comments reviewer: gpt-6.3-astra @high, gemini-4-neon @high

default effort: high
session hook: on
