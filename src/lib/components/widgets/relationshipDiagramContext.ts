import type { FeatureArchitecture } from './featureArchitecture';

export type BoardRelationshipDiagram = {
  entityIri: string;
  title: string;
  architecture: FeatureArchitecture;
};

export type RelationshipDiagramBoardContext = {
  open(diagram: BoardRelationshipDiagram): void;
  refresh(diagram: BoardRelationshipDiagram): void;
};

export const RELATIONSHIP_DIAGRAM_BOARD = Symbol('foundation.relationship-diagram-board');
