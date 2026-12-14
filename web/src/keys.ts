const apple = /Mac|iPhone|iPad|iPod/.test(navigator.platform);
export const modifier = apple ? "⌘" : "Ctrl+";

// On Apple keyboards Control belongs to native text navigation.
export function command(e: { metaKey: boolean; ctrlKey: boolean }) {
  return apple ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
}
