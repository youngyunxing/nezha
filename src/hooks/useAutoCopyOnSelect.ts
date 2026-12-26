import { useEffect, useRef } from "react";
import { attachDomCopyOnSelect } from "../utils/autoCopySelection";

/**
 * 会话文本「选中即复制」Hook：把返回的 ref 挂到会话内容根容器上即可。
 * active 为 false（界面隐藏/未显示）时摘除监听；active 重新为 true 时重新绑定。
 * 内部走 isCopyOnSelectEnabled() 与终端共用设置，并在开关切换广播后自动生效。
 */
export function useAutoCopyOnSelect<T extends HTMLElement>(active = true) {
  const ref = useRef<T | null>(null);
  useEffect(() => {
    if (!active) return;
    const el = ref.current;
    if (!el) return;
    return attachDomCopyOnSelect(el);
  }, [active]);
  return ref;
}
