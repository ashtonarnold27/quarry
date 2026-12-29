import { FileDown } from 'lucide-react';
import { useEffect, useState } from 'react';
import { useStore } from '../store/store';

const holdsFiles = (event: DragEvent) => event.dataTransfer?.types.includes('Files') ?? false;

/** Files can be dropped anywhere on the page. */
export function DropZone() {
  const [over, setOver] = useState(false);
  useEffect(() => {
    const drag = (event: DragEvent) => {
      if (!holdsFiles(event)) return;
      event.preventDefault();
      setOver(true);
    };
    const leave = (event: DragEvent) => {
      // Moving between two elements leaves one of them, but not the page.
      if (!event.relatedTarget) setOver(false);
    };
    const drop = (event: DragEvent) => {
      if (!holdsFiles(event)) return;
      event.preventDefault();
      event.stopPropagation();
      setOver(false);
      const files = [...(event.dataTransfer?.files ?? [])];
      if (files.length > 0) void useStore.getState().openFiles(files);
    };
    // The editor would paste the text of a file, so the page listens first.
    window.addEventListener('dragover', drag);
    window.addEventListener('dragleave', leave);
    window.addEventListener('drop', drop, true);
    return () => {
      window.removeEventListener('dragover', drag);
      window.removeEventListener('dragleave', leave);
      window.removeEventListener('drop', drop, true);
    };
  }, []);
  if (!over) return null;
  return (
    <div className="dropzone">
      <p>
        <FileDown size={28} aria-hidden="true" />
        Drop a CSV file to make it a table
        <small>or a .quarry file to open that database</small>
      </p>
    </div>
  );
}
