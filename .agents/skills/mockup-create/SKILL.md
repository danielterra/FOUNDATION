---
name: mockup-create
description: Create a static SVG mockup for every Foundation UX planning proposal and prepare it for exact-content review and approval.
---

# Create UX Mockup

Use this workflow whenever the primary agent creates or revises UI planning for a Foundation Feature. Maintain exactly one current, complete, self-contained static SVG mockup per UI Feature, linked from the parent `foundation:SoftwareFeature` through `foundation:hasFile`, even when planning or implementing only one story. Never create one canonical mockup per User Story. The primary agent creates and preserves the artifact, stages and verifies it in Foundation MCP, then obtains explicit user approval. This workflow authorizes only the mockup's `foundation:File` record/link before approval; it does not authorize product implementation or plan/status changes. Follow `.agents/skills/product-govern/SKILL.md` for User Story/AC approval gates and status ownership.

## Create the mockup

1. Resolve the parent SoftwareFeature and, through Foundation MCP, inspect its existing canonical mockup and every linked User Story and Acceptance Criterion, following pagination. Read the current shared Feature plan and applicable frontend-design, product-govern, and ontology-model skills. Preserve unrelated valid scenarios and approved decisions; identify scenario coverage across all linked stories and gaps for nonvisual, retired, or deferred stories. Do not make speculative or retired behavior binding.
2. Create or revise one static, self-contained SVG for the Feature, covering relevant UI scenarios across its stories. Add needed screens and states to that same coherent artifact. Use synthetic labels and values only. Do not include executable code, scripts, external resources, embedded HTML, or real user data. Do not substitute a screenshot for an editable SVG. A multi-Feature effort has a separate canonical SVG for each Feature.
3. Match the current Foundation Design System exactly: consult `src/app.css`, `src/lib/base.css`, current semantic components/catalog and typography sources. Reuse the same color variables/tokens, typography family/weight/size/line height, spacing, radii, and relevant states. Resolve token values into self-contained SVG styles without external dependencies. Record token/component source references and their mapping in the shared plan or artifact metadata. If the exact font cannot be rendered in preview, disclose the limitation and use an approved delivery path to make it available; never silently substitute a font. Do not change the Design System in the mockup task.
4. Save an immutable version outside Git in a persistent private visualization area. Use a descriptive Feature-based directory and revision or content-hash filename. Restrict directory/file permissions to the current user where supported. Never overwrite an earlier candidate.
5. Record the absolute path, SHA-256, byte size, Feature/Story/AC coverage and gaps, token/component mapping references, and a short statement of what the SVG depicts. Then continue to the preview and approval steps below.

## Storyboard frames

- Build the mockup as a sequence of clearly numbered frames. Each frame tells one user-facing part of the story.
- Match each full-screen frame to the user's current logical display size in CSS points. Do not use the Retina pixel count as the CSS viewport size. Keep controls, text, spacing, and panels at the scale used by the product.
- Do not shrink several full-screen frames into one overview sheet. Stack full-screen frames in the SVG so each frame can be viewed at 100 percent scale.
- Show the Foundation application around the feature in every frame. Include the vertical menu, the blackboard, and the relevant widget or Inspector. Include the chat area when the flow uses chat. Keep the blackboard as the main context for board and widget work.
- Do not show a widget or form as an isolated floating component. Show where it appears and what remains visible around it.
- Give each frame a short heading and one concise sentence that states what the user does or sees. Use arrows or clear step numbers to show the order.
- Show the user action and its result in separate frames when the interface changes. For example, show account setup, connection test, saved source, and the resulting Data Sync state as a sequence.
- Keep shared application chrome consistent across frames. Change only the screen state that the story advances.
- Cover relevant success, loading, empty, and failure states in the sequence. Do not compress unrelated states into one crowded frame.
- Keep text readable at the displayed scale. If the Feature needs many scenarios, use a multi-row storyboard with consistent frame sizes instead of shrinking the whole SVG.
- Before approval, check that a reader can follow each frame in order without extra chat explanation. Revise the SVG if the action, context, or outcome is unclear.

## Primary agent preview and approval

1. Resolve the parent SoftwareFeature and verify its live schema accepts `foundation:hasFile`. The canonical mockup is always linked to this Feature, including isolated-story work; do not attach duplicate copies to stories.
2. Check the Feature's existing linked mockup files and hashes. Stage the exact immutable SVG bytes as `image/svg+xml` through Foundation MCP `attach_file_to_individual` before requesting approval. If MCP needs a path, copy the artifact to its designated inbox and pass that staging path because a successful call consumes it; never pass the preserved artifact path. Verify the local digest is unchanged. If a call times out, read the Feature links before retrying.
3. Read back the Feature and file relation. Verify `foundation:hasFile`, file IRI, `foundation:hasFileType` = `foundation:FileType_SVG`, MIME `image/svg+xml`, byte size, and `foundation:fileHash` against the saved artifact. Confirm this exact revision and digest are what the user sees on the Feature blackboard before requesting approval. Approval is explicit and applies to the displayed digest; attachment does not imply acceptance.
4. When revising, preserve the earlier artifact. Stage the exact new Feature version and confirm MIME, hash, size, and readback before superseding only the previous dedicated mockup link with `remove_property_values`. Preserve unrelated files, File records, rejected drafts, physical bytes, and history. The new revision awaits explicit approval; never create duplicate links/files for the same canonical version.
5. Use the integrated browser only when requested or when the blackboard preview cannot be inspected. If used, show the exact file/revision and obtain approval for that revision. Do not open a second Foundation app or stop/restart its managed server for mockup review.

## Preview helper

The helper is a fallback for a preview outside Foundation: it serves only one validated SVG over an ephemeral `127.0.0.1` port at an unpredictable path. It does not expose a directory, follow symlinks, cache content, or load external resources. It serves repeat requests for the same bytes while the reviewer inspects the artifact, then exits at its bounded TTL or when stopped with Ctrl-C. The primary agent operates the integrated browser when that fallback is needed and requests approval.
