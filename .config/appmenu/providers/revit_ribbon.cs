// Read-only: every enabled button of Revit's ribbon, one "id \t Tab \x1f Panel \x1f [Drop-down \x1f] Item" line each.
var asm = AppDomain.CurrentDomain.GetAssemblies().First(a => a.GetName().Name == "AdWindows");
Func<object, string, object> get = (o, n) => { try { var p = o == null ? null : o.GetType().GetProperty(n); return p == null ? null : p.GetValue(o, null); } catch { return null; } };
Func<object, string> str = o => System.Text.RegularExpressions.Regex.Replace((o as string) ?? "", @"\s+", " ").Trim();
var seen = new HashSet<string>();
var sb = new System.Text.StringBuilder();
Action<object, string, int> walk = null;
walk = (item, path, depth) => {
    if (item == null || depth > 6) return;
    var label = str(get(item, "Text")); if (label == "") label = str(get(item, "AutomationName")); if (label == "") label = str(get(item, "Name"));
    var kids = get(item, "Items") as System.Collections.IEnumerable;
    if (kids != null && !(kids is string)) {
        var sub = item.GetType().Name.Contains("RowPanel") || label == "" ? path : path + "\x1f" + label;
        foreach (var k in kids) walk(k, sub, depth + 1);
        return;
    }
    var id = get(item, "Id") as string;
    if (string.IsNullOrEmpty(id) || label == "" || !Equals(get(item, "IsVisible"), true)) return;
    RevitCommandId c = null; try { c = RevitCommandId.LookupCommandId(id); } catch { }
    if (c == null) return;
    try { if (!UIApp.CanPostCommand(c)) return; } catch { return; }
    if (seen.Add(id + path)) sb.Append(id).Append('\t').Append(path).Append('\x1f').Append(label).Append('\n');
};
var ribbon = asm.GetType("Autodesk.Windows.ComponentManager").GetProperty("Ribbon").GetValue(null, null);
foreach (var tab in (System.Collections.IEnumerable)get(ribbon, "Tabs")) {
    if (!Equals(get(tab, "IsVisible"), true) || Equals(get(tab, "IsContextualTab"), true)) continue;
    foreach (var panel in (System.Collections.IEnumerable)get(tab, "Panels")) {
        var src = get(panel, "Source"); var t = str(get(src, "Title"));
        var path = str(get(tab, "Title")) + (t == "" ? "" : "\x1f" + t);
        foreach (var it in (System.Collections.IEnumerable)get(src, "Items")) walk(it, path, 0);
    }
}
// gzip + base64: the agent cuts long output
var ms = new System.IO.MemoryStream();
using (var gz = new System.IO.Compression.GZipStream(ms, System.IO.Compression.CompressionMode.Compress)) { var b = System.Text.Encoding.UTF8.GetBytes(sb.ToString()); gz.Write(b, 0, b.Length); }
Console.WriteLine("RIBBON:" + Convert.ToBase64String(ms.ToArray()));
