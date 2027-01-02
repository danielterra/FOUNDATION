# Records v5 Kanban configuration

Records v5 accepts an optional `description` next to `title`. It appears as contextual text unless it duplicates the title. An Information parent keeps its own summary in its existing tooltip, while each child Records can show its own description.

Records v5 also adds two optional properties to `presentation` when `mode` is `kanban`:

- `tagColumns`: Records column IDs, in display order; repeated IDs are ignored. Include each property in the source `fields` mapping. Values come from each record; the widget definition does not copy them. References use their resolved labels. Empty and absent values are omitted; zero and false remain visible. A tag shows at most 24 grapheme clusters, including an ellipsis. Its tooltip contains the column label and full displayed value.
- `groupOrder`: raw grouping values, in display order; repeated values are ignored. For references use the IRI, not the label. Unlisted values follow in raw-value order and the absent group is last. Every loaded record remains in a group.

Both properties are optional. When `groupOrder` is absent or an empty array, the previous grouping and order are unchanged. An explicitly present v5 property still opts the spec into v5; a v4 spec without it retains its pin. Existing filtering, sorting and pagination apply before the board groups its loaded rows.

For example, given corresponding columns and source bindings:

```json
{"mode":"kanban","titleColumn":"title","groupColumn":"status","tagColumns":["owner","priority"],"groupOrder":["fixture:pending","fixture:in-progress","fixture:done"]}
```

The semantic catalog exposes these properties to Widget Designer and MCP. Existing v4 specs remain valid and retain their contract pins during catalog synchronization and edits that do not use the new options. New specs use v5; an existing spec opts in by adding either option. Data remains in the entity and refreshes through the existing Records subscription.
