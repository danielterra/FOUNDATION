// @story foundation:UserStory_1796655524619
// @ac foundation:AcceptanceCriterion_1796655524695
export function whatsappStatusPresentation(content: string | null | undefined, imagePath: string | null | undefined, imageFailed: boolean) {
  const hasText = Boolean(content?.trim());
  const showImage = Boolean(imagePath && !imageFailed);
  return { hasText, showImage, showUnavailable: Boolean((imagePath && imageFailed) || (!hasText && !showImage)) };
}
