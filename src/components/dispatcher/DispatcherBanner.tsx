import { ArrowLeft, ArrowRight, X } from "lucide-react";
import type { DispatcherBanner as BannerModel } from "../../utils/dispatchExecutor";

export function DispatcherBanner({
  banner,
  onRevert,
  onGoTo,
  onClose,
}: {
  banner: BannerModel | null;
  onRevert: () => void;
  onGoTo: (projectId: string, taskId: string) => void;
  onClose: () => void;
}) {
  if (!banner) return null;
  return (
    <div className="dp-banner" role="status" data-testid="dispatcher-banner" data-kind={banner.kind}>
      <span className="dp-banner-text">
        {banner.kind === "jumped" ? `已跳转到「${banner.title}」` : `${banner.note ? `${banner.note} · ` : "已派发到"}「${banner.title}」`}
      </span>
      {banner.kind === "jumped" ? (
        <button type="button" className="dp-banner-btn" onClick={onRevert}>
          <ArrowLeft size={12} />
          返回
        </button>
      ) : (
        <button
          type="button"
          className="dp-banner-btn"
          onClick={() => onGoTo(banner.projectId, banner.taskId)}
        >
          <ArrowRight size={12} />
          前往
        </button>
      )}
      <button type="button" className="dp-icon-btn" aria-label="关闭提示" onClick={onClose}>
        <X size={14} />
      </button>
    </div>
  );
}
