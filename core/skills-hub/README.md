# Skills Hub (`skills-hub`)

`skills-hub` is ZenPie's exclusive skills plugin. It uses the `skills` slot with `cardinality = "exclusive"` and lazy activation, runs inside `zenpie-agent` on the desktop host, and appears in the desktop sidebar under 「工具与技能」. It lets you browse skills from local directories, Git repositories, and plugin bundles, review them, and choose which AI tools receive each skill.

## How to use

Open the skills page and turn individual skills on or off. For each skill, choose the target AI tools: all installed agent plugins, or a specific selection. The settings format is defined in [`src/lib.rs`](src/lib.rs).

Each skill then loads in one of two ways:

- **Static**: the full `SKILL.md` instructions and supporting files are synced to the selected AI tools. The host writes the files for you.
- **Dynamic**: the AI tool first sees only the skill name and a one-line summary. The full instructions load when a request matches the skill, and supporting scripts or reference files load after that, when needed.

A skill with no assignment entry is visible to every installed agent plugin in static mode. That is the default because an untoggled skill would otherwise be hard to notice.

The curated recommendations shown on an empty search come from [`catalogs/skills-curated.json`](../../catalogs/skills-curated.json). Opening that file also shows which categories the recommendations use.

## Limitations

- The plugin reads only under `$ZENPIE_SKILLS/**`, and the host enforces that boundary. Writing files to an AI tool's directory is delegated to `zenpie-agent`, so a skill takes effect only after that sync runs.
- Skill bodies and files are read when an AI tool asks for them, not when the page lists skills. Reviewing the raw files of a downloaded skill happens in `zenpie-agent`, outside this plugin.
- The manifest deliberately does not allow `raw.githubusercontent.com`. Fetching and reviewing skill text from a repository is done by the host, not by this plugin.
