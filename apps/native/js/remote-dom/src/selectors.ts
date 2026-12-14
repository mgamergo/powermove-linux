import { is, selectAll, selectOne, type Options } from 'css-select';
import { parse, type Selector } from 'css-what';

function isElement(node: Node): node is Element {
  return node.nodeType === 1;
}

// Walk in document order without recursing or concatenating a result per subtree.
function* elements(roots: Node[]): Generator<Element> {
  const pending = roots.slice().reverse();
  while (pending.length) {
    const node = pending.pop();
    if (!node || !isElement(node)) continue;
    yield node;
    for (let child = node.lastElementChild; child; child = child.previousElementSibling) {
      pending.push(child);
    }
  }
}

const adapter: NonNullable<Options<Node, Element>['adapter']> = {
  isTag: isElement,
  getChildren: (n) => [...n.childNodes],
  getParent: (n) => n.parentNode,
  getSiblings: (n) => (n.parentNode ? [...n.parentNode.childNodes] : [n]),
  prevElementSibling: (n) => (isElement(n) ? n.previousElementSibling : null),
  getAttributeValue: (n, name) => n.getAttribute(name) ?? undefined,
  hasAttrib: (n, name) => n.hasAttribute(name),
  getName: (n) => n.localName,
  getText: (n) => n.textContent ?? '',
  // We only pass direct children. css-select may append siblings of those children.
  removeSubsets: (nodes) => [...new Set(nodes)],
  existsOne: (test, nodes) => adapter.findOne(test, nodes) !== null,
  findAll(test, nodes) {
    const found: Element[] = [];
    for (const element of elements(nodes)) if (test(element)) found.push(element);
    return found;
  },
  findOne(test, nodes) {
    for (const element of elements(nodes)) if (test(element)) return element;
    return null;
  }
};

type Control = Element &
  Partial<
    Pick<HTMLInputElement, 'type' | 'checked' | 'disabled'> & Pick<HTMLOptionElement, 'selected'>
  >;

/** Property-sensitive pseudos must read live form/focus state. */
const pseudos = {
  'pm-checked': (node: Control) =>
    node.localName === 'option'
      ? !!node.selected
      : (node.type === 'checkbox' || node.type === 'radio') && !!node.checked,
  'pm-selected': (node: Control) => node.localName === 'option' && !!node.selected,
  'pm-focus': (node: Element) => node.ownerDocument.activeElement === node,
  'pm-disabled': (node: Control) => !!node.disabled,
  'pm-enabled': (node: Control) =>
    ['input', 'select', 'textarea', 'button', 'option', 'optgroup', 'fieldset'].includes(
      node.localName
    ) && !node.disabled
};
export const dynamicSelector = /:(?:checked|selected|focus|disabled|enabled)\b/;
function tokens(selector: string): Selector[][] {
  const parsed = parse(selector);
  function visit(groups: Selector[][]) {
    for (const group of groups)
      for (const token of group) {
        if (token.type === 'pseudo') {
          if (['checked', 'selected', 'focus', 'disabled', 'enabled'].includes(token.name))
            token.name = 'pm-' + token.name;
          if (Array.isArray(token.data)) visit(token.data);
        }
      }
  }
  visit(parsed);
  return parsed;
}
export function query(node: Node, selector: string, first: boolean) {
  const select = first ? selectOne : selectAll;
  return select(tokens(selector), [...node.childNodes], { adapter, pseudos, context: [node] });
}
export function matches(node: Element, selector: string): boolean {
  return is(node, tokens(selector), { adapter, pseudos });
}
