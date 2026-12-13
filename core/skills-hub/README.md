# Skills Hub (`skills-hub`)

Default **exclusive** skills management hub for ZenPie (`slot = "skills"`, `cardinality = "exclusive"`). Runs inside `zenpie-agent` on the desktop host with lazy activation (`activation = "lazy"`) and mounts into the left **Capability Center** sidebar (`ui.nav_slot = "capability"`).

## Overview

`skills-hub` implements ZenPie's `skills-hub` WIT interface (`list-index`, `load-skill`, `load-asset`) to discover skills from **local directories**, **Git repositories**, and **plugin skill bundles**, while delegating all host filesystem writes safely through `zenpie-agent` (`symlink` on macOS/Linux, unprivileged NTFS Junction on Windows, or SHA-256 tracked managed copies).

### User-Controlled Assignment & 3-Stage Disclosure

Configured in ZenPie Desktop via `MasterDetail` layout with native `zenpie-decl 1.1` controls (`status` summary + `paste_skill_import` / `import_skill_repo` declarative actions + `parse_skill_import` action):

- **Skill discovery & selection**: Toggle individual local, Git, or bundled skills; empty-query discovery and `source = "curated"` immediately surface categorized recommendations bundled from [`catalogs/skills-curated.json`](../../catalogs/skills-curated.json) (`rust`, `frontend`, `review`, `testing`, `writing`) with zero extra network permissions. `skills-capabilities` advertises `"topics"`, and `skills-curated-meta` exports topic tabs, keyword classification rules, fallback summary template, curated descriptions, and optional `hits` enrichment for UI consumers.
- **Target agents (`SettingType::AgentTargets`)**: Choose globally or per agent (`opencode`, `claude`, `codex`, `pi`, `dsh`, `zed`, and community agents) which agents receive each skill.
- **Static vs. Dynamic 3-stage disclosure (`SettingType::LoadMode`)**:
  - `static`: Syncs full `SKILL.md` instructions and directory mappings directly to selected target agents.
  - `dynamic`: Serves progressive 3-stage disclosure — **L1** compact index (name + one-line summary) -> **L2** full skill instructions on match -> **L3** supporting scripts and reference assets on demand.

## Manifest Summary

| Field | Value |
| --- | --- |
| Slot / Cardinality | `skills` / `exclusive` |
| Version | `0.0.4` |
| Runtime Host | `zenpie-agent` |
| Backend / Activation | `wasm` (`wasm32-unknown-unknown`) / `lazy` |
| UI Navigation / Layout | `capability` / `master_detail` |
| Capabilities | `http_allow_hosts = ["skills.sh", "api.github.com"]`, `storage = true`, `agent_paths = ["$ZENPIE_SKILLS/**"]` (read-only lazy skill reads; raw file review stays in host `zenpie-agent`) |

## Build & Install

```bash
cargo xtask build
zenpie plugins pack core/skills-hub
zenpie plugins install --dev core/skills-hub
```
