export type BoundPropertyItem = {
  isObjectProperty: boolean;
  value: string;
  valueEntityKind?: 'class' | 'individual';
  valueLabel?: string | null;
  valueIcon?: string | null;
  valueColor?: string | null;
  valueStatus?: { iri: string; label: string; color?: string | null; icon?: string | null } | null;
  datatype?: string | null;
  projectedProperties?: BoundPropertyProjectionPage[] | null;
};

export type BoundPropertyProjectionPage = {
  calculationState?: string;
  entityIri: string;
  propertyIri: string;
  propertyLabel: string;
  unitIri?: string | null;
  unitLabel?: string | null;
  items: BoundPropertyItem[];
  hasMore: boolean;
  nextCursor?: unknown;
  snapshotTx?: number;
};

export type BoundPropertyState = {
  calculationState?: string;
  propertyIri: string;
  propertyLabel: string;
  entityIri?: string;
  unitIri?: string | null;
  unitLabel?: string | null;
  items: BoundPropertyItem[];
  hasMore: boolean;
  cursor: unknown;
  loading: boolean;
  loadingMore: boolean;
  error: string;
  snapshotTx: number;
};

export type SemanticRecordsColumn = {
  id: string;
  label: string;
  valueType: 'text' | 'number' | 'currency' | 'percentage' | 'date' | 'date_time' | 'reference';
  unit?: string;
  sortable?: boolean;
  filterOperators?: Array<'equals' | 'contains' | 'gt' | 'gte' | 'lt' | 'lte'>;
};

export type SemanticRecordsCriteria = {
  filters: Array<{ columnId: string; operator: 'equals' | 'contains' | 'gt' | 'gte' | 'lt' | 'lte'; value: string }>;
  sort: { columnId: string; direction: 'asc' | 'desc' };
  timeRange?: { columnId: string; start: string; end: string };
};

export type SemanticRecordsSource = { alias: string; calculationState?: string; label?: string; classIri?: string };
// @story foundation:UserStory_1796701883751
// @ac foundation:AcceptanceCriterion_1798843837752
export type SemanticRecordsRow = {
  calculationStates?: Record<string, string>;
  entityIri: string;
  sourceAlias: string;
  icon?: string | null;
  values: Record<string, BoundPropertyItem[]>;
  relatedRecords?: Record<string, Record<string, BoundPropertyItem[]>>;
  relatedRecordEntityIris?: Record<string, string>;
};
export type SemanticRecordsPageState = {
  restoreCount?: number;
  rows: SemanticRecordsRow[];
  sources: SemanticRecordsSource[];
  pageInfo: { returnedCount: number; totalCount: number; hasMore: boolean; nextCursor?: string };
  loading: boolean;
  error: string;
  criteria: SemanticRecordsCriteria;
};

export type SemanticFileAssetState = {
  status: 'loading' | 'ready' | 'error';
  filePath?: string;
  fileName?: string;
  mimeType?: string;
  fileSize?: number;
};

export type SemanticEntityAvatarState = {
  status: 'loading' | 'ready' | 'unavailable' | 'error';
  fileIri?: string;
};

export type ContextualGroupMemberName = { state: 'resolved' | 'absent' | 'ambiguous' | 'error'; label: string | null; readTx: number };
export type OptimisticOutgoingMessage = { requestId: string; conversationIri: string; text: string; messageIri?: string; state: 'saving' | 'sending' };

export type EntityBindingContext = {
  getSourceEntityIri?(): string;
  getOptimisticOutgoingMessages?(conversationIri: string): OptimisticOutgoingMessage[];
  startOptimisticOutgoingMessage?(message: OptimisticOutgoingMessage): void;
  persistOptimisticOutgoingMessage?(requestId: string, messageIri: string): void;
  failOptimisticOutgoingMessage?(requestId: string): void;
  removeOptimisticOutgoingMessage?(requestId: string): void;
  get(propertyIri: string): BoundPropertyState | undefined;
  loadMore(propertyIri: string): void;
  retry(propertyIri: string): void;
  openEntity(entityIri: string): void;
  getRecords(elementId: string): SemanticRecordsPageState | undefined;
  loadRecords(elementId: string, criteria: SemanticRecordsCriteria, cursor?: string): void;
  retryRecords(elementId: string): void;
  getFileAsset(entityIri: string): SemanticFileAssetState | undefined;
  loadFileAsset(entityIri: string): void;
  getEntityAvatar(entityIri: string): SemanticEntityAvatarState | undefined;
  loadEntityAvatar(entityIri: string): void;
  getGroupConversationIri?(): string;
  getGroupMemberRevision?(): number;
  getGroupMemberName?(personIri: string): ContextualGroupMemberName | undefined;
  observeGroupMember?(personIri: string): () => void;
};

export const ENTITY_BINDING_CONTEXT = Symbol.for('foundation.semantic-entity-bindings');
