export function whatsappStatusPresentation(content: string | null | undefined, imagePath: string | null | undefined, imageFailed: boolean) {
  const hasText = Boolean(content?.trim());
  const showImage = Boolean(imagePath && !imageFailed);
  return { hasText, showImage, showUnavailable: Boolean((imagePath && imageFailed) || (!hasText && !showImage)) };
}
