import { useMemo, useState } from "react";
import type { MetadataField, Settings, SettingsPatch } from "@/lib/desktop";
import { AnimatedSelect } from "./ui/animated-select";
import { Field, SettingSwitch } from "./ui/primitives";

type Edit = (changes: SettingsPatch) => void;

const artworkOptions = [
  { value: "original", label: "Original" }, { value: "1200", label: "1200 px" },
  { value: "600", label: "600 px" }, { value: "300", label: "300 px" },
] as const;

const groups = [
  { id: "album", heading: "Album", label: "Album fields" },
  { id: "track", heading: "Track", label: "Track fields" },
] as const;

const utf8Encoder = new TextEncoder();
const INVALID_FILENAME_CHARS = /[<>:"/\\|?*\u0000-\u001f\u007f-\u009f]/;
const RESERVED_WINDOWS_NAME = /^(con|prn|aux|nul|conin\$|conout\$|com[1-9¹²³]|lpt[1-9¹²³]) *(\.|$)/i;
const IMAGE_EXTENSION = /\.(avif|bmp|gif|heic|heif|ico|jpe?g|png|svg|tiff?|webp)$/i;
const RAW_FIELD_PREFIX = /^(album|track)\//;

function invalidCoverFilename(text: string) {
  const value = text.trim();
  return utf8Encoder.encode(value).length > 220 || INVALID_FILENAME_CHARS.test(value) || value.endsWith(".")
    || RESERVED_WINDOWS_NAME.test(value) || IMAGE_EXTENSION.test(value);
}

function AdvancedMetadata({ fields, settings, patch }: {
  fields: MetadataField[]; settings: Settings; patch: Edit;
}) {
  const [search, setSearch] = useState("");
  const { album, track, total } = useMemo(() => {
    const query = search.trim().toLocaleLowerCase();
    const grouped: Record<"album" | "track", MetadataField[]> = { album: [], track: [] };
    for (const field of fields) {
      if (query && ![field.label, field.id, field.exportTag].some(value => value?.toLocaleLowerCase().includes(query))) {
        continue;
      }
      const key = field.group || field.id.split("/")[0];
      if (key === "album" || key === "track") grouped[key].push(field);
    }
    return { ...grouped, total: grouped.album.length + grouped.track.length };
  }, [fields, search]);
  const byGroup = { album, track };

  return (
    <details className="advanced-metadata">
      <summary>Advanced Qobuz metadata</summary>
      <p>Raw Qobuz fields are opt-in and independent of standard tags. The export identity is shown below each friendly label.</p>
      <Field label="Search Qobuz fields">
        <input type="search" value={search} onChange={event => setSearch(event.target.value)} placeholder="Search labels or raw paths" />
      </Field>
      {groups.map(({ id, heading, label }) => {
        const items = byGroup[id];
        return items.length > 0 && (
          <section key={id} aria-label={label}>
            <h4>{heading}</h4>
            <div className="raw-grid">
              {items.map(field => (
                <label className="raw-field" key={field.id}>
                  <input type="checkbox" checked={settings.tags[field.id] ?? false}
                    onChange={event => patch({ tags: { ...settings.tags, [field.id]: event.target.checked } })} />
                  <span>
                    <span>{field.label}</span>
                    <code>{field.rawPath || field.id}</code>
                    <code>{field.exportTag || `QOBUZ:${field.id}`}</code>
                  </span>
                </label>
              ))}
            </div>
          </section>
        );
      })}
      {total === 0 && <p>{fields.length ? "No matching Qobuz fields." : "Raw fields appear after Qobuz metadata is resolved."}</p>}
    </details>
  );
}

export function ArtworkMetadataSettings({ settings, patch, metadata }: {
  settings: Settings; patch: Edit; metadata: MetadataField[];
}) {
  const [filename, setFilename] = useState(settings.coverFilename);
  const invalid = invalidCoverFilename(filename);
  const { standard, raw } = useMemo(() => {
    const standardFields: MetadataField[] = [];
    const rawFields: MetadataField[] = [];
    for (const field of metadata) {
      if (field.eligible === false) continue;
      if (field.rawPath || RAW_FIELD_PREFIX.test(field.id)) rawFields.push(field);
      else standardFields.push(field);
    }
    return { standard: standardFields, raw: rawFields };
  }, [metadata]);

  return (
    <>
      <section className="settings-group" aria-labelledby="artwork-heading">
        <h3 id="artwork-heading">Artwork</h3>
        <p>Save the best available cover up to the chosen size beside the audio.</p>
        <SettingSwitch name="downloadCover" label="Download cover art" checked={settings.downloadCoverArt}
          description="Save a separate image beside the audio and enable artwork options."
          change={downloadCoverArt => {
            if (!downloadCoverArt && invalid) setFilename(settings.coverFilename);
            patch({ downloadCoverArt });
          }} />
        <fieldset className="artwork-options" aria-label="Artwork options" disabled={!settings.downloadCoverArt}>
          <SettingSwitch name="embedArt" label="Embed cover art" checked={settings.embedCoverArt}
            description="Put the cover image inside each downloaded audio file. When artwork is too large for a FLAC file, suonelo fits a smaller copy inside it. The separate cover image keeps its selected size."
            change={embedCoverArt => patch({ embedCoverArt })} />
          <AnimatedSelect label="Artwork resolution" value={settings.artwork} items={artworkOptions}
            disabled={!settings.downloadCoverArt} change={artwork => patch({ artwork })} />
          <Field label="Cover art filename">
            <input value={filename} placeholder="cover" aria-invalid={invalid}
              aria-describedby="cover-name-help cover-name-error" onChange={event => {
                const value = event.target.value;
                setFilename(value);
                if (!invalidCoverFilename(value)) patch({ coverFilename: value.trim() });
              }} />
            <small id="cover-name-help">Enter a name without an extension. Leave it blank to use cover.</small>
            <span id="cover-name-error" className="field-error" aria-live="polite">
              {invalid ? "Use a valid filename without an image extension." : ""}
            </span>
          </Field>
        </fieldset>
      </section>
      <section className="settings-group" aria-labelledby="metadata-heading">
        <h3 id="metadata-heading">Metadata</h3>
        <p>Disabled fields leave source tags intact. Additional fields are opt-in.</p>
        <div className="meta-grid">
          {standard.map(field => (
            <label key={field.id} className="check" title={field.description}>
              <input type="checkbox" checked={settings.tags[field.id] ?? field.defaultEnabled}
                onChange={event => patch({ tags: { ...settings.tags, [field.id]: event.target.checked } })} />
              {field.label}
            </label>
          ))}
          {!metadata.length && <span className="dim">The metadata catalog is unavailable.</span>}
        </div>
        <AdvancedMetadata fields={raw} settings={settings} patch={patch} />
      </section>
    </>
  );
}
