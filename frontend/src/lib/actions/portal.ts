// Attachment ({@attach portal}) that reparents the host element to <body> on
// mount, so position: fixed escapes any ancestor containing block (e.g.
// contain: layout on <main>). Svelte runs attachments in an effect after DOM
// insertion. That effect is queued with the element, before the $effect
// callbacks of the component that owns it, so positioning logic there that
// reads getBoundingClientRect() sees the portaled position on first run.
// Do not read reactive state here: the effect would run again on each change
// and detach and re-append the node.
export function portal(node: HTMLElement) {
	document.body.appendChild(node);
	return () => {
		node.parentNode?.removeChild(node);
	};
}
