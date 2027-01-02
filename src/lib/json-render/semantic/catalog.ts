import { defineCatalog } from '@json-render/core';
import { schema } from '@json-render/svelte/schema';
import { z } from 'zod';

const text = z.string();
const optionalText = text.optional();
const defaultSlot = ['default'];
const fact = z.object({ label: text, value: text, unit: optionalText }).strict();
const relationship = z.object({ label: text, value: text }).strict();
const entityBinding = z.object({
  source: z.literal('entity'),
  propertyIri: text.min(1),
}).strict();
const recordFilterOperator = z.enum(['equals', 'contains', 'gt', 'gte', 'lt', 'lte']);
const recordsColumn = z.object({
  id: text.min(1),
  label: text.min(1),
  valueType: z.enum(['text', 'number', 'currency', 'percentage', 'date', 'date_time', 'reference']),
  unit: optionalText,
  sortable: z.boolean().optional(),
  filterOperators: z.array(recordFilterOperator).optional(),
}).strict();
const relatedRecordsSource = z.object({
  alias: text.min(1),
  classIri: text.min(1),
  propertyIri: text.min(1),
  direction: z.enum(['incoming', 'outgoing']),
  fields: z.record(text.min(1), text.min(1)),
  cardinality: z.enum(['latest']),
  orderBy: text.min(1),
  order: z.enum(['asc', 'desc']),
  limit: z.literal(1),
}).strict();
const recordsSource = z.object({
  source: z.literal('entity'),
  propertyIri: text.min(1),
  alias: text.min(1),
  label: optionalText,
  direction: z.enum(['incoming']).optional(),
  classIri: text.min(1).optional(),
  fields: z.record(text, text.min(1)),
  relatedRecords: z.array(relatedRecordsSource).optional(),
  membershipWatch: z.object({
    classIri: text.min(1),
    predicate: text.min(1),
    objectBinding: entityBinding,
  }).strict().optional(),
}).strict();
const recordsBinding = z.object({ sources: z.array(recordsSource).min(1) }).strict();
const projectionBinding = entityBinding.extend({
  projections: z.object({ measure: text.min(1), groupBy: text.min(1) }).strict(),
}).strict();
const candidate = z.object({
  value: text,
  title: text,
  description: optionalText,
  disabled: z.boolean().optional(),
  comparison: z.record(text, text).optional(),
});

export const semanticCatalog = defineCatalog(schema, {
  components: {
    Decision: {
      contractVersion: 1,
      props: z.object({
        title: text,
        description: optionalText,
        domain: optionalText,
        selectionMode: z.enum(['single', 'multiple']),
        complexity: z.enum(['simple', 'complex']),
        groupName: optionalText,
        candidates: z.array(candidate).min(1),
        selected: z.union([text, z.array(text)]).optional(),
        comparisonFactors: z.array(text).optional(),
        consequence: optionalText,
        reversibility: z.enum(['reversible', 'hard_to_reverse', 'irreversible']).optional(),
      }),
      slots: [],
      description: 'Ajuda a escolher uma ou mais alternativas pelo domínio, volume, complexidade e fatores de comparação.',
    },
    ValueEntry: {
      contractVersion: 3,
      props: z.object({
        label: text,
        labelVisible: z.boolean().optional(),
        value: z.union([text, z.array(text)]).optional(),
        cardinality: z.enum(['single', 'multiple']).optional(),
        valueType: z.enum(['text', 'email', 'number', 'boolean', 'date', 'date_time', 'currency', 'percentage', 'url', 'code', 'markdown', 'html', 'query_config', 'recurrence_rule']),
        language: optionalText,
        description: optionalText,
        placeholder: optionalText,
        unit: optionalText,
        numericVariant: z.enum(['inline', 'card']).optional(),
        validationMessage: optionalText,
        valid: z.boolean().optional(),
        sensitive: z.boolean().optional(),
        editable: z.boolean().default(true),
        required: z.boolean().optional(),
      }),
      slots: [],
      description: 'Apresenta ou coleta um valor respeitando tipo, unidade, validação, sensibilidade e editabilidade. Para exibir um número grande ou totalizador, escolha a variante cartão numérico (numeric card).',
    },
    MediaPreview: {
      contractVersion: 2,
      props: z.object({
        label: text,
        mediaType: optionalText,
        emptyMessage: optionalText,
        compact: z.boolean().optional(),
        textAsCard: z.boolean().optional(),
      }).strict(),
      slots: [],
      description: 'Apresenta um arquivo relacionado como imagem, áudio, vídeo ou anexo, preservando a proporção e mantendo a mídia subordinada ao conteúdo.',
    },
    Message: {
      contractVersion: 1,
      props: z.object({
        label: text,
        contentLabel: optionalText,
        contextLabel: optionalText,
        compact: z.boolean().optional(),
      }).strict(),
      slots: defaultSlot,
      description: 'Apresenta uma mensagem individual com identidade do remetente, contexto, horário, texto e mídia relacionada.',
    },
    StatusUpdate: {
      contractVersion: 1,
      props: z.object({
        label: text,
        emptyMessage: optionalText,
      }).strict(),
      slots: defaultSlot,
      description: 'Apresenta uma atualização de Status com autor, tempo relativo e conteúdo visual, incluindo texto tratado como cartão visual.',
    },
    Action: {
      contractVersion: 1,
      props: z.object({
        label: text,
        icon: text,
        objective: optionalText,
        priority: z.enum(['primary', 'supporting', 'destructive']).optional(),
        frequency: z.enum(['routine', 'occasional', 'rare']).optional(),
        impact: optionalText,
        reversibility: z.enum(['reversible', 'hard_to_reverse', 'irreversible']).optional(),
        available: z.boolean().optional(),
        progress: optionalText,
        result: optionalText,
      }),
      slots: [],
      description: 'Expõe uma ação de acordo com sua prioridade, frequência, impacto, disponibilidade e resultado.',
    },
    Information: {
      contractVersion: 1,
      props: z.object({
        title: text,
        summary: optionalText,
        role: optionalText,
        priority: z.enum(['primary', 'supporting', 'supplemental']).optional(),
        urgency: z.enum(['routine', 'attention', 'urgent']).optional(),
        status: optionalText,
        layout: z.object({
          columns: z.number().int().min(1).max(6),
          childSpans: z.array(z.number().int().min(1).max(6)).max(12).optional(),
        }).strict(),
        facts: z.array(fact).optional(),
        relationships: z.array(relationship).optional(),
      }).strict(),
      slots: defaultSlot,
      description: 'Organiza informação relacionada em linhas e colunas deliberadas. Pode atribuir uma extensão de colunas a cada filho, na ordem declarada, para composições como conversa principal e fatos laterais. O primeiro filho recebe hierarquia visual primária, os grupos usam uma superfície semântica compartilhada, descrições ficam subordinadas e um único valor ligado usa o título como rótulo.',
    },
    Details: {
      contractVersion: 2,
      props: z.object({
        title: text,
        summary: optionalText,
        relevance: optionalText,
        details: z.array(z.object({ label: text, value: text })).optional(),
        initiallyExpanded: z.boolean().optional(),
      }),
      slots: [],
      description: 'Revela informação complementar sob demanda sem perder o resumo e o contexto.',
    },
    Confirmation: {
      contractVersion: 1,
      props: z.object({
        action: text,
        consequence: text,
        impact: optionalText,
        reversibility: z.enum(['reversible', 'hard_to_reverse', 'irreversible']),
        confirmLabel: optionalText,
        cancelLabel: optionalText,
        requiresConfirmation: z.boolean().default(true),
      }),
      slots: [],
      description: 'Torna explícita a consequência antes de confirmar ou cancelar uma ação.',
    },
    Comparison: {
      contractVersion: 3,
      props: z.object({
        title: text,
        metric: text,
        currentPeriod: text,
        referencePeriod: text,
        favorableDirection: z.enum(['higher', 'lower', 'neutral']),
        unavailableBaselineMessage: optionalText,
      }).strict(),
      slots: [],
      description: 'Compara valores de períodos equivalentes com números identificados por período e variação absoluta e percentual; a direção e a cor indicam se a mudança é favorável, desfavorável ou neutra. Omite a comparação quando período, unidade ou baseline não permitem uma leitura válida.',
    },
    Distribution: {
      contractVersion: 2,
      props: z.object({
        title: text,
        description: optionalText,
        emptyMessage: optionalText,
      }).strict(),
      slots: [],
      description: 'Agrupa valores numéricos projetados de uma coleção por valores literais ou referências projetadas, contabiliza itens sem agrupamento e informa total e cobertura da coleção paginada.',
    },
    RelationshipDiagram: {
      contractVersion: 1,
      props: z.object({
        title: text,
        projection: z.enum(['architecture']).optional(),
        emptyMessage: optionalText,
      }).strict(),
      slots: [],
      description: 'Apresenta uma prévia de relações e permite abri-las na lousa usando seus controles de navegação.',
    },
    Records: {
      contractVersion: 5,
      props: z.object({
        title: text,
        description: optionalText.describe('Descrição contextual visível deste quadro; omitir quando não houver contexto adicional.'),
        columns: z.array(recordsColumn).min(1),
        defaultSort: z.object({ columnId: text.min(1), direction: z.enum(['asc', 'desc']) }).strict(),
        presentation: z.object({
          mode: z.enum(['table', 'list', 'grid', 'kanban', 'timeline', 'gallery']),
          titleColumn: optionalText,
          previewColumn: optionalText,
          timestampColumn: optionalText,
          groupColumn: optionalText,
          tagColumns: z.array(text.min(1)).optional().describe('IDs de colunas de Records para tags, em ordem. Os valores vêm de cada entidade; omitir para preservar o comportamento anterior.'),
          groupOrder: z.array(text.min(1)).optional().describe('Ordem das colunas Kanban pelos valores brutos do agrupador ou IRIs, nunca pelos rótulos. Valores novos ou ausentes vêm depois; omitir preserva a ordem anterior.'),
          imageColumn: optionalText,
        }).strict().optional(),
        pageSize: z.number().int().min(1).max(100).optional(),
        emptyMessage: optionalText,
      }).strict(),
      slots: [],
      description: 'Permite inspecionar uma coleção estruturada e refiná-la com filtros, ordenação e paginação. No Kanban, tagColumns seleciona IDs de colunas na ordem exibida; groupOrder ordena valores brutos ou IRIs de referência, sem copiar dados. Valores não listados e ausentes vêm depois.',
    },
    Transcription: {
      contractVersion: 8,
      props: z.object({
        title: text,
        columns: z.array(recordsColumn).min(2),
        defaultSort: z.object({ columnId: text.min(1), direction: z.enum(['asc', 'desc']) }).strict(),
        initialWindow: z.enum(['latest', 'earliest']).default('latest'),
        senderColumn: text.min(1),
        timestampColumn: text.min(1),
        contentColumn: text.min(1),
        quoteColumn: optionalText,
        groupColumn: optionalText,
        mediaColumn: optionalText,
        mediaTypeColumn: optionalText,
        mediaStatusColumn: optionalText,
        extractionStatusColumn: optionalText,
        payloadTypeColumn: optionalText,
        messageStatusColumn: optionalText,
        ingestionStatus: z.object({ sourceAlias: text.min(1), field: text.min(1) }).strict().optional(),
        pageSize: z.number().int().min(1).max(100).optional(),
        emptyMessage: optionalText,
      }).strict(),
      slots: [],
      description: 'Apresenta mensagens como uma conversa cronológica, com remetente, horário, conteúdo, citação, agrupamento e mídia vinculados ao vivo à ontologia; em grupos, cada mensagem identifica quem a enviou. Por padrão abre na janela das mensagens mais recentes; páginas anteriores são inseridas antes mantendo a ordem cronológica.',
    },
  },
  actions: {
    announce: { params: z.object({ message: text.max(500) }), description: 'Apresenta uma mensagem local no widget.' },
    perform: { params: z.object({}).strict(), description: 'Executa uma ação local explicitamente conectada pelo widget.' },
    setState: { params: z.object({ statePath: text, value: z.unknown() }), description: 'Atualiza estado local do widget.' },
    pushState: { params: z.object({ statePath: text, value: z.unknown() }), description: 'Adiciona valor ao estado local do widget.' },
    removeState: { params: z.object({ statePath: text, index: z.number() }), description: 'Remove valor do estado local do widget.' },
    validateForm: { params: z.object({ formPath: text }), description: 'Valida formulário local.' },
  },
});

const entityBindingContract = {
  type: 'object',
  additionalProperties: false,
  properties: {
    source: { type: 'string', const: 'entity', description: 'Lê da entidade declarada em foundation:rendersEntity.' },
    propertyIri: { type: 'string', minLength: 1, description: 'IRI da propriedade da ontologia lida no runtime.' },
  },
  required: ['source', 'propertyIri'],
};

const componentBindingTargets: Record<string, string[]> = {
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

export function semanticComponentPropsContract(componentId: string) {
  const definition = semanticCatalog.data.components[componentId as keyof typeof semanticCatalog.data.components];
  if (!definition) return null;
  const propsSchema = definition.props.toJSONSchema() as Record<string, unknown>;
  const targets = componentBindingTargets[componentId];
  if (targets) {
    propsSchema['x-foundation-element-bindings'] = {
      type: 'object',
      additionalProperties: false,
      properties: Object.fromEntries(targets.map((target) => [target, componentId === 'Distribution' && target === 'collection'
        ? projectionBinding.toJSONSchema()
        : (componentId === 'Records' && target === 'records') || (componentId === 'Transcription' && target === 'messages')
          ? recordsBinding.toJSONSchema()
        : entityBindingContract])),
      description: 'Bindings declarados no elemento JSON, ao lado de type/props. O valor é lido da entidade em foundation:rendersEntity e nunca copiado para specSource.',
    };
  }
  return propsSchema;
}

export function semanticActionsContract() {
  return Object.entries(semanticCatalog.data.actions).map(([id, definition]) => ({
    id,
    description: definition.description,
    paramsSchema: definition.params.toJSONSchema(),
  }));
}

export const semanticCatalogManifest = {
  version: 2,
  source: 'src/lib/json-render/semantic/catalog.ts',
  componentIds: Object.keys(semanticCatalog.data.components),
  actionIds: Object.keys(semanticCatalog.data.actions),
  components: Object.entries(semanticCatalog.data.components).map(([id, definition]) => ({
    id,
    contractVersion: definition.contractVersion,
    description: definition.description,
    propsSchema: semanticComponentPropsContract(id),
    slots: definition.slots,
  })),
} as const;
