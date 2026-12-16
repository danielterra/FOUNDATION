---
name: mockup-create
description: Create a static SVG mockup for every Foundation UX planning proposal and prepare it for exact-content review and approval.
---

# Create UX Mockup

Use this workflow whenever the UX role prepares or revises an interface proposal for a Foundation Feature or User Story. The UX specialist creates and preserves the mockup; the primary agent attaches it to the planning entity so the user can review it on the Foundation blackboard, then obtains explicit approval. This workflow authorizes only the mockup's temporary `foundation:File` record/link before approval; it does not authorize product implementation, plan/status changes, or approval on the user's behalf.

## UX specialist

1. Read the approved story/AC scope, current Feature plan, UX guide, product workflow, and ontology modeling guide. Reuse approved decisions and keep the mockup within that scope.
2. Create one static, self-contained SVG that communicates the proposed user-visible screen or interaction. Use synthetic labels and values only. Do not include executable code, scripts, external resources, embedded HTML, or real user data. Do not substitute a screenshot for an editable SVG.
3. Save an immutable version outside Git in a persistent private visualization area. Use a descriptive Feature/Story-based directory and a revision or content-hash filename. Restrict directory/file permissions to the current user where supported. Do not overwrite an earlier candidate; a revision is a new artifact.
4. Return the absolute path, SHA-256, byte size, covered Feature/Story/AC IRIs, and a short statement of what the SVG depicts. Do not write to Foundation MCP or attach the file.

## Primary agent preview and approval

1. Resolve the single planning target and verify its live schema. Use the User Story when the mockup belongs to one story; use its shared Feature when it covers multiple stories together. Across Features, choose one approved primary target and reference it from the others instead of attaching in bulk. Verify that the target class accepts `foundation:hasFile`.
2. Check existing linked mockup files by `foundation:fileHash` and avoid duplicate attachments. Attach the exact immutable SVG bytes as `image/svg+xml` through Foundation MCP `attach_file_to_individual` before requesting approval. If the MCP needs a path, copy the file to its designated inbox and pass the staging path, since a successful call consumes that source. Never pass the preserved artifact path. Verify its SHA-256 remains unchanged. In-memory/base64 transfer is acceptable when supported. If a call times out, read the target's linked files before retrying.
3. Read back the target and file relation. Verify `foundation:hasFile`, file IRI, `foundation:hasFileType` = `foundation:FileType_SVG`, byte size, and `foundation:fileHash` against the saved artifact; confirm the attachment call used MIME `image/svg+xml`. The User Story and Feature classes inherit `hasFile`, and the Inspector's `FileGrid` renders SVG previews. Then ask the user to inspect the Story/Feature on the lousa and approve or request changes to that exact revision. Include its revision and SHA-256. Approval remains explicit; recording the preview does not imply acceptance.
4. When the user requests a revision, preserve the earlier local artifact. Save the next numbered/hash-named SVG and attach it to the same target first. Read it back and verify its identity/hash. Only then remove the previous mockup's specific `hasFile` link with Foundation MCP `remove_property_values`; never remove other attachments, retract a `foundation:File`, or delete physical files/history. The latest revision awaits its own explicit approval. If it is rejected, remove only its `hasFile` link after the replacement is verified, preserving the rejected File entity and bytes as history.
5. Use the integrated browser only when requested or when the blackboard preview cannot be inspected. If used, show the exact file/revision and obtain approval for that revision. Do not open a second Foundation app or stop/restart its managed server for mockup review.

## Preview helper

The helper is a fallback for a preview outside Foundation: it serves only one validated SVG over an ephemeral `127.0.0.1` port at an unpredictable path. It does not expose a directory, follow symlinks, cache content, or load external resources. It serves repeat requests for the same bytes while the reviewer inspects the artifact, then exits at its bounded TTL or when stopped with Ctrl-C. The primary agent, not the UX specialist, operates the integrated browser when that fallback is needed and requests approval.
