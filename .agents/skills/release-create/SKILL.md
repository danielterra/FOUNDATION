---
name: release-create
description: "Creates a Foundation Desktop release by bumping the version, updating CHANGELOG and README, recording the release in Foundation MCP, and committing, tagging, and publishing it on GitHub."
---

# Release Foundation Desktop

## Applicable skill

Follow `.agents/skills/devops-manage/SKILL.md` for branch, tag, build, and deployment constraints.

## Release baseline

Read the current Desktop version in `src-tauri/Cargo.toml` and `package.json`. Resolve Foundation Desktop (`foundation:SoftwareProduct_1780673643997`) and enumerate its linked `foundation:SoftwareRelease` records through Foundation MCP. Verify the latest applicable Desktop release against published GitHub release history and the corresponding Desktop Git tag, then inspect the commits from that tag to the release candidate.

When Desktop has no linked release records, use the verified published or tagged Desktop history as the baseline. Legacy releases linked to Foundation CORE (`foundation:FoundationProduct`) may corroborate the baseline when their version matches the Desktop release artifacts or tag. Preserve the historical records and continue Desktop versioning from the verified baseline.

---

## Instructions

### Step 0 — Product status integrity gate

Before changing release files, run `$product-integrity-audit` for Foundation Desktop (`foundation:SoftwareProduct_1780673643997`). If the release changes the Core pin or ships affected Core capability or seed changes, audit that applicable Foundation CORE slice (`foundation:FoundationProduct`) at the Core revision that Desktop will use. Compare to the previous release's pin where applicable. Stop release preparation while an applicable audit reports a Blocker. Route code or criteria drift through `$feature-code-sync`, planning through `$feature-plan`, and incomplete validation through the primary agent. Resolve scope questions explicitly and retain the audit reports with the release work notes.

### Step 1 — Determine the next version

Analyze the commits since the verified Desktop release tag:
- Any `feat:` commit → **minor** bump (e.g. `0.4.1` → `0.5.0`)
- Only `fix:` / `refactor:` / `chore:` commits → **patch** bump (e.g. `0.5.0` → `0.5.1`)
- Breaking changes → **major** bump

State the new version clearly before proceeding.

### Step 2 — Update version files

Update the version string in **both** files atomically (read each before editing):
- `src-tauri/Cargo.toml` — `version = "X.Y.Z"`
- `package.json` — `"version": "X.Y.Z"`

### Step 3 — Update CHANGELOG.md

Prepend a new entry at the top of `CHANGELOG.md` (after the header), following Keep a Changelog format:

```markdown
## [X.Y.Z] - YYYY-MM-DD

### Added
- ...

### Changed
- ...

### Fixed
- ...

### Refactored
- ...
```

Only include sections that have content. Derive entries from the commit list.

### Step 4 — Create SoftwareRelease individual via MCP

Use `assert_individual` to create the release, then `add_property_values` to set each property:

```
assert_individual(operations: [{
  class_iri: "foundation:SoftwareRelease",
  label: "FOUNDATION vX.Y.Z",
  comment: "<one-line summary>",
  properties: [
    {property_iri: "foundation:releaseOf",    values: ["foundation:SoftwareProduct_1780673643997"]},
    {property_iri: "foundation:versionNumber", values: ["X.Y.Z"]},
    {property_iri: "foundation:licenseType",   values: ["<verified license for this release>"]},
    {property_iri: "foundation:releaseDate",   values: ["YYYY-MM-DD"]},
    {property_iri: "foundation:changelog",     values: ["<semicolon-separated list of commit subjects>"]},
    {property_iri: "foundation:hasStatus",     values: ["foundation:Completed"]}
  ]
}])
```

Use today's date from the system context (`currentDate`).

### Step 5 — Reconcile and verify the ontology seed

1. Use Foundation MCP to verify tool records against the runtime registry and confirm that the release's code-referenced ontology IRIs resolve. Route missing, retired, and changed product contracts through the corresponding approved Feature workflow. Resume after reconciliation and readback.
2. When the approved release changes the shared Feature-plan schema, verify that its required vocabulary is available through the owning Core seed or Desktop ontology installer. Keep individual plans and approval records in the live ontology.
3. For an applicable Core seed change, generate the seed from the tracked Core Turtle and verify it against the reviewed allowlist. Run these commands from the Desktop repository root, with the sibling Core checkout on the revision under review, following [the ontology base pipeline](../../../scripts/ontology-base-pipeline/README.md):

   ```sh
   cargo run --manifest-path scripts/ontology-base-pipeline/Cargo.toml -- export-sql
   cargo run --manifest-path scripts/ontology-base-pipeline/Cargo.toml -- verify
   ```

4. Review `../foundation-core/assets/ontology.sql` in the sibling Core repository. Verify that the Desktop pin references the reviewed Core revision in the authorized release delivery.

### Step 6 — Query Foundation Desktop features

Start from the product to get only features actually linked to it:

1. Enumerate `SoftwareFeature` individuals whose `foundation:partOfProduct` is `foundation:SoftwareProduct_1780673643997`. Follow search pagination and preserve project-specific scope.
2. For each feature IRI, call `describe_individual` to get its label, comment, and status.
3. Include features with status `foundation:Completed` or `foundation:InProgress`. Skip `foundation:Pending`.
4. Use the `comment` field as the one-line description (truncate/summarize if too long).
5. Sort entries alphabetically by label.
6. Map status to display tag:
   - `foundation:Completed` → `` `[finalizado]` ``
   - `foundation:InProgress` → `` `[em desenvolvimento]` ``

### Step 7 — Update README.md

- Update `**Version X.Y.Z**` line
- Update download badge URLs to the new version
- Update the Changelog badge version label
- If installers are not yet built, keep the download badges commented out
- Replace (or create) the `## Features` section **between the badges and `## Quick Start`** with the list from Step 6:

```markdown
## Features

- **Feature Name**: one-line description. `[finalizado]`
- **Feature Name**: one-line description. `[em desenvolvimento]`
```

One entry per feature, single sentence, status tag at the end.

### Step 8 — Commit (all files in one amend-friendly commit)

Stage all changed files **by name** (never `git add -A`):
```
git add src-tauri/Cargo.toml src-tauri/Cargo.lock package.json CHANGELOG.md README.md
```

Commit with:
```
chore: release vX.Y.Z
```

### Step 9 — Tag and push

```bash
git tag vX.Y.Z
git push
git push origin vX.Y.Z
```

### Step 10 — GitHub Release

```bash
gh release create vX.Y.Z --title "FOUNDATION vX.Y.Z" --notes "..."
```

Release notes should mirror the CHANGELOG entry in condensed form.

---

## Rules

- **Never amend a commit that has already been pushed and tagged** without explicit user request
- **Always read files before editing** them
- If `Cargo.lock` changed (it will, due to version bump), include it in the same commit
- The tag must point to the release commit — if a follow-up commit is needed, move the tag with `git tag -d` + recreate + `git push origin --force vX.Y.Z`
- Confirm the final version with the user if the bump type is ambiguous
