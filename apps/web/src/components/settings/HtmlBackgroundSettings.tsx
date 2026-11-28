import { useRef, useState } from "react";
import { T, useGT } from "gt-react";
import { FileUpIcon, Trash2Icon } from "lucide-react";

import {
  removeHtmlBackground,
  saveHtmlBackground,
  setHtmlBackgroundEnabled,
  setHtmlBackgroundOpacity,
  useHtmlBackground,
} from "../../htmlBackgroundStore";
import { useActiveSchemeId } from "../../hooks/useActiveScheme";
import { getThemeDefinition } from "../../themePalette";
import { Button } from "../ui/button";
import { Switch } from "../ui/switch";
import { toastManager } from "../ui/toast";

const MAX_FILE_BYTES = 25 * 1024 * 1024;

const SAMPLE_HTML = `<!doctype html>
<html><head><meta charset="utf-8"><style>
html,body{margin:0;height:100%;overflow:hidden;background:#05060a}canvas{display:block}
</style></head><body><canvas id="c"></canvas><script>
const c=document.getElementById("c"),x=c.getContext("2d");
let w,h,p={x:innerWidth/2,y:innerHeight/2},t={...p};
function r(){w=c.width=innerWidth;h=c.height=innerHeight}
r();addEventListener("resize",r);
addEventListener("mousemove",e=>{t.x=e.clientX;t.y=e.clientY});
function f(ts){
  p.x+=(t.x-p.x)*.06;p.y+=(t.y-p.y)*.06;
  x.fillStyle="rgba(5,6,10,.08)";x.fillRect(0,0,w,h);
  for(let i=0;i<3;i++){
    const a=ts/900+i*2.1;
    const g=x.createRadialGradient(p.x+Math.cos(a)*120,p.y+Math.sin(a*1.3)*90,0,p.x,p.y,260);
    g.addColorStop(0,["#7c3aed","#22d3ee","#f472b6"][i]+"cc");g.addColorStop(1,"transparent");
    x.fillStyle=g;x.fillRect(0,0,w,h);
  }
  requestAnimationFrame(f);
}
requestAnimationFrame(f);
</script></body></html>`;

export function HtmlBackgroundSettings() {
  const gt = useGT();
  const schemeId = useActiveSchemeId();
  const setting = useHtmlBackground(schemeId);
  const schemeLabel =
    (schemeId ? getThemeDefinition(schemeId)?.label : null) ?? gt("Default appearance");
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const [reading, setReading] = useState(false);

  const importFile = async (event: React.ChangeEvent<HTMLInputElement>) => {
    const file = event.currentTarget.files?.[0];
    event.currentTarget.value = "";
    if (file === undefined) return;
    if (file.size > MAX_FILE_BYTES) {
      toastManager.add({
        type: "error",
        title: gt("File is too large"),
        description: gt("Choose an HTML file smaller than 25 MB."),
      });
      return;
    }
    setReading(true);
    try {
      const html = await file.text();
      saveHtmlBackground(schemeId, { html, name: file.name });
    } catch {
      toastManager.add({
        type: "error",
        title: gt("Could not read file"),
        description: gt("Try another HTML file."),
      });
    } finally {
      setReading(false);
    }
  };

  return (
    <div className="space-y-3 px-3 py-3 sm:px-4">
      <p className="text-xs text-muted-foreground">
        {gt("Saved for the {label} color scheme.", { label: schemeLabel })}
      </p>
      <div className="flex flex-wrap items-center gap-2">
        <input
          ref={fileInputRef}
          type="file"
          accept=".html,.htm,text/html"
          className="sr-only"
          onChange={(event) => void importFile(event)}
        />
        <Button
          size="xs"
          variant="outline"
          disabled={reading}
          onClick={() => fileInputRef.current?.click()}
        >
          <FileUpIcon className="mx-1 size-3.5" />
          <T>Import HTML</T>
        </Button>
        <Button
          size="xs"
          variant="ghost"
          onClick={() =>
            saveHtmlBackground(schemeId, { html: SAMPLE_HTML, name: "Sample glow.html" })
          }
        >
          <T>Try sample</T>
        </Button>
        {setting === null ? null : (
          <Button size="xs" variant="ghost" onClick={() => removeHtmlBackground(schemeId)}>
            <Trash2Icon className="mx-1 size-3.5" />
            <T>Remove</T>
          </Button>
        )}
      </div>

      {setting === null ? (
        <p className="text-xs text-muted-foreground">
          {gt(
            "Import an HTML file to run it as an interactive background. It is sandboxed so it cannot reach the app, may load https assets, and may use the GPU while visible.",
          )}
        </p>
      ) : (
        <>
          <div className="flex items-center justify-between gap-3">
            <span className="min-w-0 truncate text-xs font-medium text-foreground">
              {setting.name}
            </span>
            <Switch
              checked={setting.enabled}
              aria-label={gt("Enable HTML background")}
              onCheckedChange={(checked) => setHtmlBackgroundEnabled(schemeId, checked)}
            />
          </div>
          <div className="flex items-center gap-3">
            <span className="text-xs text-muted-foreground">
              <T>Opacity</T>
            </span>
            <input
              type="range"
              min={10}
              max={100}
              step={5}
              value={Math.round(setting.opacity * 100)}
              aria-label={gt("Background opacity")}
              className="settings-slider min-w-0 flex-1"
              onChange={(event) =>
                setHtmlBackgroundOpacity(schemeId, Number(event.currentTarget.value) / 100)
              }
            />
            <output className="min-w-10 text-right font-mono text-xs tabular-nums text-foreground">
              {Math.round(setting.opacity * 100)}%
            </output>
          </div>
        </>
      )}
    </div>
  );
}
