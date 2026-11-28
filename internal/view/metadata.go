package view

// metadataCoreTS contains the shared TypeScript metadata validation and merging
// helpers used by React, Solid, and Svelte view layers.
const metadataCoreTS = `type Dict = Record<string, unknown>;

const metadataKeys = ['title', 'description', 'keywords', 'alternates', 'robots', 'openGraph'];
const alternatesKeys = ['canonical'];
const robotsKeys = ['index', 'follow'];
const openGraphKeys = ['title', 'description', 'url', 'images'];

function record(value: unknown, where: string, keys: string[]): Dict {
	if (typeof value !== 'object' || value === null || Array.isArray(value)) throw new Error('bifrost: ' + where + ' must be an object');
	const result = value as Dict;
	for (const key of Object.keys(result)) {
		if (result[key] === undefined) continue;
		if (!keys.includes(key)) throw new Error('bifrost: unsupported ' + where + ' key "' + key + '"; supported keys: ' + keys.join(', '));
	}
	return result;
}

function text(value: unknown, where: string): string {
	if (typeof value !== 'string') throw new Error('bifrost: ' + where + ' must be a string');
	return value;
}

function flag(value: unknown, where: string): boolean {
	if (typeof value !== 'boolean') throw new Error('bifrost: ' + where + ' must be a boolean');
	return value;
}

function list(value: unknown, where: string): string[] {
	if (typeof value === 'string') return [value];
	if (Array.isArray(value) && value.every(item => typeof item === 'string')) return value as string[];
	throw new Error('bifrost: ' + where + ' must be a string or an array of strings');
}

function merge(values: unknown[]): Dict {
	const merged: Dict = {};
	for (const value of values) {
		if (value === undefined) continue;
		const source = record(value, 'metadata', metadataKeys);
		for (const key of Object.keys(source)) {
			if (source[key] !== undefined) merged[key] = source[key];
		}
	}
	return merged;
}
`

// submitHelperTS is the shared progressive-enhancement form submission helper
// included in virtual:bifrost/navigation across React, Solid, and Svelte.
const submitHelperTS = `export type SubmitOptions = {
  action?: string;
  method?: string;
  replace?: boolean;
  onSuccess?: (response: Response) => void;
  onError?: (error: unknown) => void;
};

export async function submit(
  target: HTMLFormElement | FormData,
  options: SubmitOptions = {},
): Promise<Response> {
  const form = typeof HTMLFormElement !== "undefined" && target instanceof HTMLFormElement ? target : undefined;
  const action = options.action ?? form?.getAttribute("action") ?? location.pathname + location.search;
  const method = (options.method ?? form?.getAttribute("method") ?? "post").toUpperCase();
  const data = form ? new FormData(form) : target;
  const url = new URL(action, location.href);
  if (method === "GET") {
    const params = new URLSearchParams();
    for (const [key, value] of data.entries()) {
      if (typeof value === "string") params.append(key, value);
    }
    url.search = params.toString();
    if (options.replace) await replace(url.href);
    else await navigate(url.href);
    const synthetic = new Response(null, { status: 200 });
    options.onSuccess?.(synthetic);
    return synthetic;
  }
  form?.setAttribute("data-bifrost-pending", "true");
  form?.setAttribute("aria-busy", "true");
  try {
    const response = await fetch(url.href, {
      method,
      body: data,
      credentials: "same-origin",
    });
    if (response.redirected) {
      if (options.replace) await replace(response.url);
      else await navigate(response.url);
    } else if (response.ok) {
      await refresh();
    }
    if (response.ok || response.redirected) {
      options.onSuccess?.(response);
    } else {
      options.onError?.(response);
    }
    return response;
  } catch (error) {
    options.onError?.(error);
    throw error;
  } finally {
    form?.removeAttribute("data-bifrost-pending");
    form?.removeAttribute("aria-busy");
  }
}
`
