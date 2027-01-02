export function FileTags({ tags }: { tags?: string[] }) {
  if (!tags?.length) return null;
  return <span className="inline-flex max-w-full items-center gap-1 overflow-hidden text-[10px]">{tags.slice(0, 3).map(tag => <button key={tag} type="button" className="truncate rounded bg-app-accent/10 px-1 text-app-accent" onClick={event => { event.stopPropagation(); window.dispatchEvent(new CustomEvent('desktop-filter-tag', { detail: { tag } })); }}>#{tag}</button>)}{tags.length > 3 && <span>+{tags.length - 3}</span>}</span>;
}
