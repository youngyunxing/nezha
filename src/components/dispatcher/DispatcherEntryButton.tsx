import { Sparkles } from "lucide-react";
import { useI18n } from "../../i18n";

export function DispatcherEntryButton({ onClick }: { onClick: () => void }) {
  const { t } = useI18n();
  return (
    <button
      type="button"
      className="dp-entry-btn"
      title={t("dispatcher.entryHint")}
      aria-label={t("dispatcher.entryAria")}
      onClick={onClick}
    >
      <Sparkles size={13} strokeWidth={2.2} color="var(--accent)" />
      <span className="dp-entry-btn-label">{t("dispatcher.entryButton")}</span>
      <kbd className="dp-kbd">⌘K</kbd>
    </button>
  );
}
