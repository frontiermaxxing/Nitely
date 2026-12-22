import { useEffect, useState } from "react";

/** Copies a link to paste in a chat or a pull request. Without the clipboard, the link shows to copy by hand. */
export function CopyLink(props: { url: string; className?: string; title?: string }) {
  const [copied, setCopied] = useState<"yes" | "failed" | null>(null);
  useEffect(() => {
    if (copied !== "yes") return;
    const id = setTimeout(() => setCopied(null), 2000);
    return () => clearTimeout(id);
  }, [copied]);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(props.url);
      setCopied("yes");
    } catch {
      setCopied("failed");
    }
  };
  return (
    <>
      <button className={`link${props.className ? ` ${props.className}` : ""}`} onClick={copy} title={props.title ?? props.url}>
        {copied === "yes" ? "Link copied" : "Copy link"}
      </button>
      {copied === "failed" && <span className="mono small">{props.url}</span>}
    </>
  );
}
