// Building the page without markup strings (design decision 13).
//
// Every string a view passes becomes a text node, so an issue body, a task
// input or a result that holds `<script>` or `<img onerror>` shows as those
// characters and never runs. There is no way here to set HTML, and the lint
// config refuses innerHTML and its relatives anywhere in src/.

/** What a child of an element may be: text, another node, or nothing. */
export type Child = Node | string | number | null | undefined | false | readonly Child[];

/** Attributes, properties and listeners for {@link h}. */
export interface Props {
  class?: string | undefined;
  id?: string;
  /** Any other attribute, set with setAttribute: a value is always text. */
  attrs?: Record<string, string | undefined>;
  /** Listeners, by event name. */
  on?: { [K in keyof HTMLElementEventMap]?: (event: HTMLElementEventMap[K]) => void };
}

/** An element with text children, set as text. */
export function h<K extends keyof HTMLElementTagNameMap>(
  tag: K,
  props: Props | null = null,
  ...children: Child[]
): HTMLElementTagNameMap[K] {
  const el = document.createElement(tag);
  if (props) {
    if (props.class) el.className = props.class;
    if (props.id) el.id = props.id;
    for (const [name, value] of Object.entries(props.attrs ?? {})) {
      if (value === undefined) continue;
      // An on* attribute would be script: listeners go through `on`.
      if (/^on/i.test(name)) throw new Error(`h(): set listeners with \`on\`, not the ${name} attribute`);
      if (/^(href|src|action|formaction)$/i.test(name) && !isSafeUrl(value)) {
        throw new Error(`h(): refusing ${name}=${JSON.stringify(value)}: only same-page and http(s) links`);
      }
      el.setAttribute(name, value);
    }
    for (const [name, listener] of Object.entries(props.on ?? {})) {
      el.addEventListener(name, listener as EventListener);
    }
  }
  append(el, children);
  return el;
}

/** A link the page may follow: a hash route, a path on the board, or http(s). */
export function isSafeUrl(value: string): boolean {
  const trimmed = value.trim();
  if (trimmed.startsWith("#") || (trimmed.startsWith("/") && !trimmed.startsWith("//"))) return true;
  try {
    const url = new URL(trimmed);
    return url.protocol === "https:" || url.protocol === "http:";
  } catch {
    return false;
  }
}

/** Append children to a node, strings as text nodes. */
export function append(parent: Node, children: readonly Child[]): void {
  for (const child of children) {
    if (child === null || child === undefined || child === false) continue;
    if (Array.isArray(child)) {
      append(parent, child as readonly Child[]);
    } else if (child instanceof Node) {
      parent.appendChild(child);
    } else if (typeof child === "string" || typeof child === "number") {
      parent.appendChild(document.createTextNode(String(child)));
    }
  }
}

/** Replace every child of a node. */
export function replace(parent: Element, ...children: Child[]): void {
  parent.replaceChildren();
  append(parent, children);
}
