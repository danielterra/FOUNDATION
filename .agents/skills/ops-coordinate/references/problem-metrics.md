# Problem measurement contract

## Required process

Each Problem must have at least one objective measure before confirmation. A missing schema does not prevent a new `Pending` report, observation of the symptom or diagnosis. Preserve source evidence and legacy states. Use a count, a rate, a duration or a binary invariant. Define what zero and one mean for an invariant. Give each independent safety condition its own measure.

1. Identify the Problem, metric revision, unit, comparison operator and numeric target. Define the method, population, time window and exclusions before the test. Specify the denominator for a rate. Use the same scope for each comparison.
2. Measure a baseline. Record the value, observation time with time zone, source evidence and tested revision or environment. Keep the baseline immutable. A missing observation or an empty denominator cannot count as zero.
3. Before diagnosis confirmation, verify the typed links, baseline, target and method through MCP. Give Daniel the exact test for success. If evidence or a typed contract is missing, keep a new report Pending. Use [ontology modeling](../../ontology-model/SKILL.md) for a schema gap. Do not encode fields in prose, JSON strings, labels or board order.
4. Carry the metric IRI and original test through planning, dispatch and acceptance. At verification append a new observation with the same method. Check the operator against the target for every required measure. Report missing, partial or incomparable results separately. Preserve a failed attempt. A revised definition needs its own baseline and explicit decision.
5. In a read-only audit, report legacy gaps. Leave previous decisions and statuses intact. Do not invent historical measurements. Apply this contract when the affected work next needs a measurement decision.

## Current limits to verify before use

Read the live schema again. `Problem.benchmarkedBy` links competitive research. `KeyResult.successCriteria`, `KPI.kpiTargetValue` and `KPI.kpiCurrentValue` store strings. `AcceptanceCriterionValidation` records a validation attempt. None of these alone supplies a typed Problem baseline and a series of comparable observations. Check for later extensions before proposing a schema change.

## Proposed minimum schema for Daniel's decision

This design is a proposal only. The names below are candidates in the `foundation:` namespace. They do not authorize any schema or data write. Check for equivalent terms, unit support and conflicts first. Reuse compatible properties. Keep all existing classes and instances valid.

| Subject | Property | Range | Required for the decision |
| --- | --- | --- | --- |
| `ProblemResolutionMetric` | `metricProblem` | `Problem` | One owner per definition. A Problem can have several measures. |
| Same | `metricUnit` | `qudt:Unit` | One verified unit, including a dimensionless unit for a ratio or binary test |
| Same | `metricOperator` | `xsd:string` | One of `eq`, `lt`, `le`, `gt`, `ge` |
| Same | `metricTarget` | `xsd:decimal` | One target in that unit |
| Same | `metricMethod` | `xsd:string` | One reproducible measurement instruction |
| Same | `metricPopulation` | `xsd:string` | One inclusion rule when the population matters |
| Same | `metricWindow` | `xsd:duration` | One duration for a time window when applicable |
| Same | `baselineObservation` | `MetricObservation` | One original observation of this definition before confirmation |
| `MetricObservation` | `observesMetric` | `ProblemResolutionMetric` | One definition per observation |
| Same | `observedValue` | `xsd:decimal` | One measured result |
| Same | `observedAt` | `xsd:dateTime` | One timestamp with time zone |
| Same | `sampleSize` | `xsd:nonNegativeInteger` | The denominator for a rate |
| Same | `observationEvidence` | `owl:Thing` | At least one verified evidence record with source, environment and revision |

The definition IRI identifies one immutable metric revision. A changed definition gets a new IRI. Keep the original IRI on the original evidence. Create the definition first if separately approved. Attach its baseline only after the observation exists. Check that the observation points back to the same definition. Reject a rate with no samples. Enforce completeness at the workflow gate. Do not add a global required field to legacy Problems.
