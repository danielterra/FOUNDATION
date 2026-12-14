type MemberTarget = { iri: string; groupIri: string };
type ObservedMember = MemberTarget & { visible: boolean; release?: () => void };

// @story foundation:UserStory_1796618839514
// @ac foundation:AcceptanceCriterion_1796618852719
/** Track only senders whose messages intersect the transcript viewport. */
export function createVisibleMemberObserver(
  retain: (personIri: string) => (() => void) | undefined,
  Observer: typeof IntersectionObserver | undefined = globalThis.IntersectionObserver,
) {
  const rows = new Map<HTMLElement, ObservedMember>();
  let observer: IntersectionObserver | undefined;
  function refresh(entry: ObservedMember) {
    entry.release?.();
    entry.release = entry.visible && entry.iri && entry.groupIri ? retain(entry.iri) : undefined;
  }
  function observe(node: HTMLElement, target: MemberTarget) {
    const member: ObservedMember = { ...target, visible: false };
    rows.set(node, member);
    function updateObservation() {
      if (!member.iri || !member.groupIri) {
        observer?.unobserve(node);
        member.visible = false;
        refresh(member);
        return;
      }
      if (!observer && Observer) {
        observer = new Observer((entries) => {
          for (const entry of entries) {
            const current = rows.get(entry.target as HTMLElement);
            if (!current || current.visible === entry.isIntersecting) continue;
            current.visible = entry.isIntersecting;
            refresh(current);
          }
        }, { root: node.closest('.transcription-scroll') });
      }
      observer?.observe(node);
      refresh(member);
    }
    updateObservation();
    return {
      update(next: MemberTarget) {
        if (member.iri === next.iri && member.groupIri === next.groupIri) return;
        member.iri = next.iri;
        member.groupIri = next.groupIri;
        updateObservation();
      },
      destroy() {
        member.release?.();
        member.release = undefined;
        observer?.unobserve(node);
        rows.delete(node);
      },
    };
  }
  return {
    observe,
    destroy() {
      for (const member of rows.values()) { member.release?.(); member.release = undefined; }
      rows.clear();
      observer?.disconnect();
    },
  };
}
