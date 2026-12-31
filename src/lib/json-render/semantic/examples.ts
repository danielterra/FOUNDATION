import type { Spec } from '@json-render/core';

export const semanticExamples: Record<string, Spec & { elements: Record<string, Record<string, any>> }> = {
  RelationshipDiagram: {
    root: 'relationships',
    elements: { relationships: { type: 'RelationshipDiagram', children: [], props: { title: 'Relações', projection: 'architecture' } } },
  },
  Decision: {
    root: 'model-choice',
    elements: { 'model-choice': { type: 'Decision', children: [], props: { title: 'Modelo de IA', description: 'Escolha pelo uso e pelos fatores de comparação.', selectionMode: 'single', complexity: 'complex', candidates: [{ value: 'fast', title: 'Rápido', description: 'Responde depressa', comparison: { Preço: 'Baixo', Contexto: 'Médio' } }, { value: 'capable', title: 'Mais capaz', description: 'Bom para análise', comparison: { Preço: 'Médio', Contexto: 'Alto' } }], selected: { $bindState: '/selectedModel' }, comparisonFactors: ['Preço', 'Contexto'], consequence: 'Usado nas próximas conversas.' } } },
    state: { selectedModel: 'capable' },
  },
  ValueEntry: {
    root: 'amount',
    elements: { amount: { type: 'ValueEntry', children: [], props: { label: 'Valor mensal', value: { $bindState: '/monthlyAmount' }, valueType: 'currency', unit: 'BRL', numericVariant: 'card', valid: true, editable: false } } },
    state: { monthlyAmount: '1200' },
  },
  MediaPreview: {
    root: 'attachment',
    elements: { attachment: { type: 'MediaPreview', children: [], props: { label: 'Conteúdo recebido', compact: true, textAsCard: true }, bindings: { file: { source: 'entity', propertyIri: 'foundation:exampleAttachment' }, text: { source: 'entity', propertyIri: 'foundation:exampleText' } } } },
  },
  Message: {
    root: 'message',
    elements: {
      message: { type: 'Message', children: ['media'], props: { label: 'Mensagem', contentLabel: 'Conteúdo', contextLabel: 'Conversa' }, bindings: { sender: { source: 'entity', propertyIri: 'foundation:exampleSender' }, conversation: { source: 'entity', propertyIri: 'foundation:exampleConversation' }, timestamp: { source: 'entity', propertyIri: 'foundation:exampleTimestamp' }, content: { source: 'entity', propertyIri: 'foundation:exampleContent' } } },
      media: { type: 'MediaPreview', children: [], props: { label: 'Mídia', compact: true }, bindings: { file: { source: 'entity', propertyIri: 'foundation:exampleAttachment' } } },
    },
  },
  StatusUpdate: {
    root: 'status-update',
    elements: {
      'status-update': { type: 'StatusUpdate', children: ['media'], props: { label: 'Atualização' }, bindings: { author: { source: 'entity', propertyIri: 'foundation:exampleAuthor' }, timestamp: { source: 'entity', propertyIri: 'foundation:exampleTimestamp' } } },
      media: { type: 'MediaPreview', children: [], props: { label: 'Conteúdo', textAsCard: true }, bindings: { file: { source: 'entity', propertyIri: 'foundation:exampleAttachment' }, text: { source: 'entity', propertyIri: 'foundation:exampleText' } } },
    },
  },
  Action: {
    root: 'sync',
    elements: { sync: { type: 'Action', children: [], props: { label: 'Sincronizar agora', icon: 'sync', objective: 'Buscar novos dados da conta.', priority: 'primary', frequency: 'occasional', available: true }, on: { press: { action: 'announce', params: { message: 'A sincronização foi solicitada.' } } } } },
  },
  Information: {
    root: 'account-overview',
    elements: {
      'account-overview': { type: 'Information', children: ['account-balance', 'account-status'], props: { title: 'Conta principal', summary: 'Visão organizada em duas colunas.', layout: { columns: 2 } } },
      'account-balance': { type: 'Information', children: [], props: { title: 'Saldo atual', layout: { columns: 1 }, facts: [{ label: 'Disponível', value: 'R$ 4.250,00' }] } },
      'account-status': { type: 'Information', children: [], props: { title: 'Estado da conta', layout: { columns: 1 }, facts: [{ label: 'Última sincronização', value: 'Hoje, 10:30' }, { label: 'Instituição', value: 'Banco local' }] } },
    },
  },
  Details: {
    root: 'transaction',
    elements: { transaction: { type: 'Details', children: [], props: { title: 'Transação', summary: 'Compra no mercado', relevance: 'Detalhes para conferência', details: [{ label: 'Data', value: '05/11/2026' }, { label: 'Valor', value: 'R$ 82,40' }] } } },
  },
  Confirmation: {
    root: 'delete',
    elements: { delete: { type: 'Confirmation', children: [], props: { action: 'Excluir esta entidade', consequence: 'Os dados vinculados serão removidos.', impact: 'A ação não pode ser desfeita.', reversibility: 'irreversible' }, on: { confirm: { action: 'announce', params: { message: 'Consequência confirmada no preview local.' } }, cancel: { action: 'announce', params: { message: 'Confirmação cancelada sem alterar dados.' } } } } },
  },
  Comparison: {
    root: 'monthly-income-comparison',
    elements: {
      'monthly-income-comparison': {
        type: 'Comparison',
        children: [],
        props: { title: 'Receita realizada', metric: 'Receita', currentPeriod: 'Mês atual até hoje', referencePeriod: 'Mesmo intervalo do mês anterior', favorableDirection: 'higher' },
        bindings: {
          current: { source: 'entity', propertyIri: 'foundation:totalActualIncome' },
          reference: { source: 'entity', propertyIri: 'foundation:previousMonthActualIncome' },
          periodStart: { source: 'entity', propertyIri: 'foundation:budgetStartDate' },
          periodEnd: { source: 'entity', propertyIri: 'foundation:budgetEndDate' },
        },
      },
    },
  },
  Distribution: {
    root: 'distribution',
    elements: {
      distribution: {
        type: 'Distribution',
        children: [],
        props: { title: 'Valores por grupo', description: 'Distribuição da medida por agrupamento.' },
        bindings: {
          collection: {
            source: 'entity',
            propertyIri: 'foundation:exampleCollection',
            projections: { measure: 'foundation:exampleMeasure', groupBy: 'foundation:exampleGroup' },
          },
        },
      },
    },
  },
  Records: {
    root: 'ledger',
    elements: {
      ledger: {
        type: 'Records',
        children: [],
        props: {
          title: 'Movimentações',
          columns: [
            { id: 'date', label: 'Data', valueType: 'date', sortable: true, filterOperators: ['equals', 'gt', 'lt'] },
            { id: 'description', label: 'Detalhe', valueType: 'text', sortable: true, filterOperators: ['contains', 'equals'] },
            { id: 'amount', label: 'Valor', valueType: 'currency', unit: 'BRL', sortable: true, filterOperators: ['gt', 'lt', 'equals'] },
          ],
          defaultSort: { columnId: 'date', direction: 'desc' },
          pageSize: 25,
        },
        bindings: {
          records: {
            sources: [{
              source: 'entity',
              alias: 'payments',
              propertyIri: 'foundation:examplePayments',
              fields: { date: 'foundation:hasStartTime', description: 'foundation:transactionDescription', amount: 'foundation:transactionAmount' },
            }],
          },
        },
      },
    },
  },
  Transcription: {
    root: 'conversation',
    elements: {
      conversation: {
        type: 'Transcription',
        children: [],
        props: {
          title: 'Conversa',
          columns: [
            { id: 'sender', label: 'Remetente', valueType: 'reference' },
            { id: 'timestamp', label: 'Horário', valueType: 'date_time', sortable: true },
            { id: 'content', label: 'Mensagem', valueType: 'text' },
            { id: 'media', label: 'Mídia', valueType: 'reference' },
            { id: 'mediaType', label: 'Tipo de mídia', valueType: 'text' },
            { id: 'mediaStatus', label: 'Estado da mídia', valueType: 'text' },
            { id: 'extractionStatus', label: 'Estado do conteúdo', valueType: 'text' },
            { id: 'payloadType', label: 'Tipo de mensagem', valueType: 'text' },
            { id: 'messageStatus', label: 'Estado do envio', valueType: 'reference' },
          ],
          defaultSort: { columnId: 'timestamp', direction: 'asc' },
          initialWindow: 'latest',
          senderColumn: 'sender',
          timestampColumn: 'timestamp',
          contentColumn: 'content',
          mediaColumn: 'media',
          mediaTypeColumn: 'mediaType',
          mediaStatusColumn: 'mediaStatus',
          extractionStatusColumn: 'extractionStatus',
          payloadTypeColumn: 'payloadType',
          messageStatusColumn: 'messageStatus',
          ingestionStatus: { sourceAlias: 'ingestion', field: 'status' },
          pageSize: 25,
        },
        bindings: {
          messages: {
            sources: [{
              source: 'entity',
              alias: 'messages',
              propertyIri: 'foundation:exampleConversationMessages',
              fields: {
                sender: 'foundation:exampleSender',
                timestamp: 'foundation:exampleTimestamp',
                content: 'foundation:exampleContent',
                media: 'foundation:exampleMedia',
                mediaType: 'foundation:exampleMediaType',
                mediaStatus: 'foundation:exampleMediaStatus',
                extractionStatus: 'foundation:exampleExtractionStatus',
                payloadType: 'foundation:examplePayloadType',
                messageStatus: 'foundation:exampleMessageStatus',
              },
              relatedRecords: [{
                alias: 'ingestion',
                classIri: 'foundation:IngestionItem',
                propertyIri: 'foundation:ingestionSourceEntity',
                direction: 'incoming',
                fields: { status: 'foundation:ingestionItemStatus' },
                cardinality: 'latest',
                orderBy: 'foundation:ingestionReceivedAt',
                order: 'desc',
                limit: 1,
              }],
            }],
          },
        },
      },
    },
  },
};
