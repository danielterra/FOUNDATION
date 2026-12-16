const ENTITY_IRI = /\b[a-zA-Z][a-zA-Z0-9_]*:(?!\/\/)[a-zA-Z][a-zA-Z0-9_.-]*\b/;
const EXACT_ENTITY_IRI = new RegExp(`^${ENTITY_IRI.source}$`);

export function shouldResolveIriText(text, ancestors = []) {
	if (ancestors.includes('a') || ancestors.includes('pre')) return false;
	if (ancestors.includes('code')) return EXACT_ENTITY_IRI.test(text.trim());
	return ENTITY_IRI.test(text);
}
