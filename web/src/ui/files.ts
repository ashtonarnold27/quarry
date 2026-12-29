import { useStore } from '../store/store';

let input: HTMLInputElement | undefined;

/** Hands the visitor a file. */
export function saveFile(content: BlobPart, name: string) {
  const link = document.createElement('a');
  link.href = URL.createObjectURL(new Blob([content]));
  link.download = name;
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 10_000);
}

/** Lets the visitor choose files and opens them. They never leave the page. */
export function pickFiles(accept: string) {
  input?.remove();
  input = document.createElement('input');
  input.type = 'file';
  input.accept = accept;
  input.multiple = accept !== '.quarry';
  input.hidden = true;
  input.onchange = () => {
    void useStore.getState().openFiles([...(input?.files ?? [])]);
  };
  document.body.append(input);
  input.click();
}
