// @story foundation:UserStory_1774441958106
// @ac foundation:AcceptanceCriterion_1798551930973
const secondsFormat = new Intl.NumberFormat('pt-BR', { maximumFractionDigits: 1 });

export function formatElapsed(seconds) {
	if (!Number.isFinite(seconds) || seconds < 0) return '';
	const total = Math.floor(seconds);
	const hours = Math.floor(total / 3600);
	const minutes = Math.floor(total / 60) % 60;
	const remainder = total % 60;
	return [
		hours && hours + ' h',
		minutes && minutes + ' min',
		(remainder || !total) && remainder + ' s'
	].filter(Boolean).join(' ');
}

export function formatGenerationDuration(ms) {
	if (!Number.isFinite(ms) || ms < 0) return '';
	if (ms < 100) return ms + ' ms';
	const tenths = Math.round(ms / 100);
	if (tenths < 600) return secondsFormat.format(tenths / 10) + ' s';
	return formatElapsed(Math.max(60, ms / 1000));
}
