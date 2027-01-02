import { validateSpec, type Spec } from '@json-render/core';
import { componentCatalog } from '../catalog';
import { semanticCatalog } from './catalog';

type ActionBinding = { action?: string; params?: Record<string, unknown> };
type EntityPropertyBinding = { source?: string; propertyIri?: string; projections?: Record<string, string> };
type RecordsSourceBinding = {
  source?: string;
  propertyIri?: string;
  alias?: string;
  direction?: 'incoming';
  classIri?: string;
  fields?: Record<string, string>;
  relatedRecords?: Array<{
    alias?: string;
    classIri?: string;
    propertyIri?: string;
    direction?: 'incoming' | 'outgoing';
    fields?: Record<string, string>;
    cardinality?: 'latest';
    orderBy?: string;
    order?: 'asc' | 'desc';
    limit?: 1;
  }>;
  membershipWatch?: { classIri?: string; predicate?: string; objectBinding?: EntityPropertyBinding };
};
type RecordsBinding = { sources?: RecordsSourceBinding[] };
type ElementWithActions = { type?: string; children?: string[]; on?: Record<string, ActionBinding | ActionBinding[]>; bindings?: Record<string, EntityPropertyBinding | RecordsBinding> };

const allowedEvents: Record<string, string[]> = {
  Decision: ['change'],
  ValueEntry: ['change'],
  MediaPreview: [],
  Message: [],
  StatusUpdate: [],
  Action: ['press'],
  Information: [],
  Details: [],
  Confirmation: ['confirm', 'cancel'],
  Comparison: [],
  Distribution: [],
  RelationshipDiagram: [],
  Records: [],
  Transcription: [],
};

export type SemanticSpecValidation = { success: true; spec: Spec } | { success: false; message: string };

function validateSemanticTree(input: Record<string, unknown>) {
  if (typeof input.root !== 'string' || !input.root.trim() || !input.elements || typeof input.elements !== 'object' || Array.isArray(input.elements)) {
    return 'A especificação está incompleta. Informe o elemento raiz e o mapa de elementos.';
  }

  const elements = input.elements as Record<string, Record<string, unknown>>;
  if (!Object.keys(elements).length || !Object.hasOwn(elements, input.root)) {
    return 'A especificação está incompleta. O elemento raiz precisa existir no mapa de elementos.';
  }

  const edges = new Map<string, string[]>();
  for (const [elementId, element] of Object.entries(elements)) {
    if (!element || typeof element !== 'object' || Array.isArray(element)) {
      return `O elemento ${elementId} precisa ser um objeto.`;
    }
    if (Object.keys(element).some((key) => !['type', 'props', 'children', 'on', 'visible', 'bindings'].includes(key))) {
      return `O elemento ${elementId} contém campos fora do contrato semântico.`;
    }
    if (!Array.isArray(element.children) || element.children.some((child) => typeof child !== 'string' || !child.trim())) {
      return `O elemento ${elementId} precisa declarar children como uma lista explícita de identificadores.`;
    }

    edges.set(elementId, [...element.children] as string[]);
  }

  const reachable = new Set<string>();
  const active = new Set<string>();
  const parentByChild = new Map<string, string>();
  const visit = (elementId: string): string | null => {
    if (!Object.hasOwn(elements, elementId)) return `A especificação referencia o elemento inexistente ${elementId}.`;
    if (active.has(elementId)) return `A especificação contém um ciclo no elemento ${elementId}.`;
    if (reachable.has(elementId)) return `O elemento ${elementId} está conectado mais de uma vez à árvore.`;
    active.add(elementId);
    reachable.add(elementId);
    for (const child of edges.get(elementId) ?? []) {
      const previousParent = parentByChild.get(child);
      if (previousParent) return `O elemento ${child} possui mais de um elemento pai.`;
      parentByChild.set(child, elementId);
      const error = visit(child);
      if (error) return error;
    }
    active.delete(elementId);
    return null;
  };

  const treeError = visit(input.root);
  if (treeError) return treeError;
  const orphan = Object.keys(elements).find((elementId) => !reachable.has(elementId));
  if (orphan) return `O elemento ${orphan} não está conectado à raiz por um slot declarado.`;
  return null;
}

function describeCatalogIssues(issues: Array<{ path: PropertyKey[]; message: string }>) {
  return issues.slice(0, 3).map((issue) => {
    const path = issue.path.map((segment) => typeof segment === 'number' ? `[${segment}]` : String(segment)).join('.').replace(/\.\[/g, '[') || 'raiz';
    return `${path}: dados fora do contrato`;
  });
}

export function validateSemanticSpec(input: unknown): SemanticSpecValidation {
  if (!input || typeof input !== 'object' || Array.isArray(input)) {
    return { success: false, message: 'A especificação semântica precisa ser um objeto JSON.' };
  }

  const treeError = validateSemanticTree(input as Record<string, unknown>);
  if (treeError) return { success: false, message: treeError };

  const catalogResult = semanticCatalog.validate(input);
  if (!catalogResult.success) {
    const details = catalogResult.error ? describeCatalogIssues(catalogResult.error.issues) : [];
    const detailText = details.length ? ` Campos incompatíveis: ${details.join('; ')}.` : '';
    return { success: false, message: `A especificação não corresponde ao catálogo semântico. Verifique os tipos de intenção e seus dados obrigatórios.${detailText}` };
  }

  const structuralResult = validateSpec(input as Spec, { checkOrphans: true });
  if (!structuralResult.valid) {
    return { success: false, message: 'A especificação está incompleta. Verifique o elemento principal e os componentes filhos.' };
  }

  const elements = (input as Spec).elements as Record<string, ElementWithActions>;
  for (const element of Object.values(elements)) {
    const type = element?.type;
    if (!type || !(type in allowedEvents)) {
      return { success: false, message: 'A especificação semântica contém uma intenção não reconhecida.' };
    }

    const componentSchema = semanticCatalog.data.components[type as keyof typeof semanticCatalog.data.components];
    const props = (element as ElementWithActions & { props?: Record<string, unknown> }).props ?? {};
    const resolvedProps = Object.fromEntries(Object.entries(props).map(([key, value]) => {
      if (value && typeof value === 'object' && !Array.isArray(value) && '$bindState' in value) return [key, ''];
      return [key, value];
    }));
    const propsValidation = componentSchema?.props.safeParse(resolvedProps);
    if (!propsValidation?.success) {
      const details = propsValidation?.error ? describeCatalogIssues(propsValidation.error.issues) : [];
      const detailText = details.length ? ` Campos incompatíveis: ${details.join('; ')}.` : '';
      return { success: false, message: `Uma intenção contém dados ou tipos incompatíveis com o catálogo semântico.${detailText}` };
    }
    if (element.children?.length && !componentSchema.slots.includes('default')) {
      return { success: false, message: 'A intenção contém componentes filhos, mas não declara um slot compatível.' };
    }
    if (type === 'Information') {
      const layout = props.layout as { columns?: number; childSpans?: number[] } | undefined;
      if (layout?.childSpans && (layout.childSpans.length !== (element.children?.length ?? 0)
        || layout.childSpans.some((span) => span > Number(layout.columns ?? 1)))) {
        return { success: false, message: 'A distribuição de colunas precisa declarar uma extensão válida para cada filho.' };
      }
    }
    const propertyBindings = element.bindings ?? {};
    const bindingTargets: Record<string, string[]> = {
      ValueEntry: ['value'],
      MediaPreview: ['file', 'text'],
      Message: ['sender', 'conversation', 'timestamp', 'content'],
      StatusUpdate: ['author', 'timestamp'],
      Information: ['facts', 'relationships'],
      Details: ['details'],
      Comparison: ['current', 'reference', 'periodStart', 'periodEnd'],
      Distribution: ['collection'],
      Records: ['records'],
      Transcription: ['messages'],
    };
    for (const [target, binding] of Object.entries(propertyBindings)) {
      if (type === 'Records' || type === 'Transcription') {
        const expectedTarget = type === 'Records' ? 'records' : 'messages';
        if (target !== expectedTarget || !binding || typeof binding !== 'object' || Array.isArray(binding)
          || Object.keys(binding).some((key) => key !== 'sources')) {
          return { success: false, message: 'O vínculo precisa declarar uma única lista de coleções.' };
        }
        const sources = (binding as RecordsBinding).sources;
        if (!Array.isArray(sources) || sources.length === 0) {
          return { success: false, message: 'A coleção precisa vincular ao menos uma propriedade da entidade.' };
        }
        const aliases = new Set<string>();
        const columnIds = new Set((Array.isArray(props.columns) ? props.columns : []).map((column) => String((column as { id?: unknown }).id ?? '')));
        for (const source of sources) {
          if (!source || typeof source !== 'object' || Array.isArray(source)
            || Object.keys(source).some((key) => !['source', 'propertyIri', 'alias', 'label', 'direction', 'classIri', 'fields', 'membershipWatch', 'relatedRecords'].includes(key))
            || source.source !== 'entity'
            || typeof source.propertyIri !== 'string' || !source.propertyIri.trim()
            || (source.direction !== undefined && source.direction !== 'incoming')
            || (source.classIri !== undefined && (typeof source.classIri !== 'string' || !source.classIri.trim()))
            || (source.direction === 'incoming' && !source.classIri)
            || typeof source.alias !== 'string' || !source.alias.trim() || aliases.has(source.alias)
            || !source.fields || typeof source.fields !== 'object' || Array.isArray(source.fields)) {
            return { success: false, message: 'A coleção precisa de propriedade, alias único e projeções válidas.' };
          }
          aliases.add(source.alias);
          for (const [columnId, propertyIri] of Object.entries(source.fields)) {
            if (!columnIds.has(columnId) || typeof propertyIri !== 'string' || !propertyIri.trim()) {
              return { success: false, message: 'Uma projeção referencia uma coluna inexistente ou não informa a propriedade.' };
            }
          }
          const relatedAliases = new Set<string>();
          for (const related of source.relatedRecords ?? []) {
            if (!related || typeof related.alias !== 'string' || !related.alias.trim() || relatedAliases.has(related.alias)
              || typeof related.classIri !== 'string' || !related.classIri.trim()
              || typeof related.propertyIri !== 'string' || !related.propertyIri.trim()
              || !['incoming', 'outgoing'].includes(related.direction ?? '')
              || !related.fields || typeof related.fields !== 'object' || Array.isArray(related.fields)
              || related.cardinality !== 'latest' || typeof related.orderBy !== 'string' || !related.orderBy.trim()
              || !['asc', 'desc'].includes(related.order ?? '') || related.limit !== 1
              || Object.values(related.fields).some((iri) => typeof iri !== 'string' || !iri.trim())) {
              return { success: false, message: 'Uma relação correlacionada precisa de alias, classe, propriedade e seleção do registro atual válidos.' };
            }
            relatedAliases.add(related.alias);
          }
          if (source.membershipWatch) {
            const watch = source.membershipWatch;
            const objectBinding = watch.objectBinding;
            if (Object.keys(watch).some((key) => !['classIri', 'predicate', 'objectBinding'].includes(key))
              || typeof watch.classIri !== 'string' || !watch.classIri.trim()
              || typeof watch.predicate !== 'string' || !watch.predicate.trim()
              || !objectBinding || objectBinding.source !== 'entity'
              || typeof objectBinding.propertyIri !== 'string' || !objectBinding.propertyIri.trim()
              || Object.keys(objectBinding).some((key) => !['source', 'propertyIri'].includes(key))) {
              return { success: false, message: 'A observação de entrada precisa declarar classe, propriedade e vínculo ao objeto do titular.' };
            }
          }
        }
        continue;
      }
      const allowedBindingKeys = type === 'Distribution' ? ['source', 'propertyIri', 'projections'] : ['source', 'propertyIri'];
      const entityBinding = binding as EntityPropertyBinding;
      if (!bindingTargets[type]?.includes(target)
        || !binding
        || typeof binding !== 'object'
        || Object.keys(binding).some((key) => !allowedBindingKeys.includes(key))
        || entityBinding.source !== 'entity'
        || typeof entityBinding.propertyIri !== 'string'
        || !entityBinding.propertyIri.trim()) {
        return { success: false, message: 'Um vínculo de dados não é compatível com a intenção ou não informa uma propriedade da entidade.' };
      }
      if (type === 'Distribution') {
        const projections = entityBinding.projections;
        if (!projections || typeof projections !== 'object' || Array.isArray(projections)
          || Object.keys(projections).sort().join(',') !== 'groupBy,measure'
          || Object.values(projections).some((iri) => typeof iri !== 'string' || !iri.trim())) {
          return { success: false, message: 'A intenção Distribution precisa vincular uma projeção numérica e uma projeção de agrupamento.' };
        }
      }
    }
    if (type === 'Details' && !propertyBindings.details && !Array.isArray(props.details)) {
      return { success: false, message: 'A intenção Details precisa declarar detalhes ou vinculá-los a uma propriedade da entidade.' };
    }
    if (type === 'Comparison' && (!propertyBindings.current || !propertyBindings.reference || !propertyBindings.periodStart || !propertyBindings.periodEnd)) {
      return { success: false, message: 'A intenção Comparison precisa vincular a métrica e o período para evitar comparar intervalos incompatíveis.' };
    }
    if (type === 'Distribution' && !propertyBindings.collection) {
      return { success: false, message: 'A intenção Distribution precisa vincular uma coleção da entidade.' };
    }
    if (type === 'Records') {
      const recordsBinding = propertyBindings.records as RecordsBinding | undefined;
      if (!recordsBinding || !Array.isArray(recordsBinding.sources) || !recordsBinding.sources.length) {
        return { success: false, message: 'A intenção Records precisa vincular uma coleção da entidade.' };
      }
      const columns = Array.isArray(props.columns) ? props.columns as Array<{ id: string; sortable?: boolean; filterOperators?: string[] }> : [];
      const columnIds = new Set<string>();
      for (const column of columns) {
        if (columnIds.has(column.id)) return { success: false, message: 'Cada coluna de Records precisa de um identificador único.' };
        columnIds.add(column.id);
      }
      const defaultSort = props.defaultSort as { columnId?: unknown; direction?: unknown } | undefined;
      const presentation = props.presentation as Record<string, unknown> | undefined;
      if (presentation) {
        const required: Record<string, string[]> = {
          table: [], list: ['titleColumn'], grid: ['titleColumn'],
          kanban: ['titleColumn', 'groupColumn'], timeline: ['titleColumn', 'timestampColumn'],
          gallery: ['titleColumn', 'imageColumn'],
        };
        const mode = String(presentation.mode);
        if (!required[mode] || required[mode].some(key => !presentation[key])) {
          return { success: false, message: 'A apresentação de Records não tem os campos obrigatórios.' };
        }
        for (const key of ['titleColumn', 'previewColumn', 'timestampColumn', 'groupColumn', 'imageColumn']) {
          if (presentation[key] && !columnIds.has(String(presentation[key]))) {
            return { success: false, message: 'A apresentação de Records referencia uma coluna inexistente.' };
          }
        }
        for (const key of ['tagColumns', 'groupOrder']) {
          const values = presentation[key];
          if (values !== undefined && (mode !== 'kanban' || !Array.isArray(values))) {
            return { success: false, message: 'A configuração de tags e ordem exige a apresentação Kanban.' };
          }
        }
        if (Array.isArray(presentation.tagColumns) && presentation.tagColumns.some(id => !columnIds.has(String(id)))) {
          return { success: false, message: 'Uma tag de Records referencia uma coluna inexistente.' };
        }
        if (mode === 'timeline' && !columns.some(c => c.id === presentation.timestampColumn && ['date', 'date_time'].includes(String((c as { valueType?: string }).valueType)))) {
          return { success: false, message: 'A linha do tempo precisa de uma coluna de data.' };
        }
      }
      const sortableDefault = columns.find((column) => column.id === defaultSort?.columnId);
      if (!sortableDefault || sortableDefault.sortable === false) {
        return { success: false, message: 'A ordenação inicial de Records precisa usar uma coluna ordenável.' };
      }
      for (const source of recordsBinding.sources) {
        for (const columnId of Object.keys(source.fields ?? {})) {
          if (!columnIds.has(columnId)) return { success: false, message: 'Uma projeção de Records referencia uma coluna inexistente.' };
        }
      }
    }
    if (type === 'Transcription') {
      const messageBinding = propertyBindings.messages as RecordsBinding | undefined;
      const columns = Array.isArray(props.columns) ? props.columns as Array<{ id: string; valueType?: string }> : [];
      const columnIds = new Set(columns.map(({ id }) => id));
      if (!messageBinding || !Array.isArray(messageBinding.sources) || !messageBinding.sources.length) {
        return { success: false, message: 'A intenção Transcription precisa vincular as mensagens à entidade.' };
      }
      if (![props.senderColumn, props.timestampColumn, props.contentColumn, props.quoteColumn, props.groupColumn, props.mediaColumn, props.mediaTypeColumn, props.mediaStatusColumn, props.extractionStatusColumn, props.payloadTypeColumn, props.messageStatusColumn]
        .filter((value) => typeof value === 'string' && value.length > 0)
        .every((value) => columnIds.has(String(value)))) {
        return { success: false, message: 'Transcription precisa apontar remetente, horário e conteúdo para campos projetados.' };
      }
      if (props.quoteColumn && !columns.some(({ id, valueType }) => id === props.quoteColumn && valueType === 'reference')) {
        return { success: false, message: 'A citação precisa apontar para uma coluna de referência.' };
      }
      if (props.groupColumn && !columns.some(({ id, valueType }) => id === props.groupColumn && valueType === 'reference')) {
        return { success: false, message: 'O agrupamento precisa apontar para uma coluna de referência.' };
      }
      if (messageBinding.sources.some((source) => !Object.keys(source.fields ?? {}).length
        || Object.keys(source.fields ?? {}).some((columnId) => !columnIds.has(columnId)))) {
        return { success: false, message: 'As projeções de Transcription precisam corresponder aos campos declarados.' };
      }
      const ingestionStatus = props.ingestionStatus as { sourceAlias?: unknown; field?: unknown } | undefined;
      if (ingestionStatus && !messageBinding.sources.some((source) => source.relatedRecords?.some((related) =>
        related.alias === ingestionStatus.sourceAlias && Object.hasOwn(related.fields ?? {}, String(ingestionStatus.field ?? ''))))) {
        return { success: false, message: 'O estado de ingestão precisa apontar para um campo de uma relação correlacionada.' };
      }
    }

    for (const [eventName, bindingValue] of Object.entries(element.on ?? {})) {
      if (!allowedEvents[type].includes(eventName)) {
        return { success: false, message: 'A especificação solicita uma interação que não está disponível para essa intenção.' };
      }

      for (const binding of Array.isArray(bindingValue) ? bindingValue : [bindingValue]) {
        if (!binding.action || !(binding.action in semanticCatalog.data.actions)) {
          return { success: false, message: 'A especificação solicita uma ação local não permitida.' };
        }
        const actionSchema = semanticCatalog.data.actions[binding.action as keyof typeof semanticCatalog.data.actions]?.params;
        if (!actionSchema?.safeParse(binding.params ?? {}).success) {
          return { success: false, message: 'A especificação contém parâmetros inválidos para uma ação local.' };
        }
      }
    }
  }

  return { success: true, spec: input as Spec };
}

export function validateLegacyJsonSpec(input: unknown) {
  const catalogResult = componentCatalog.validate(input);
  const structuralResult = input && typeof input === 'object' ? validateSpec(input as Spec) : { valid: false };
  return catalogResult.success && structuralResult.valid;
}
