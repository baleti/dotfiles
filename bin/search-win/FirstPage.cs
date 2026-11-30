using System;
using System.IO;
using System.Text;
using System.Text.RegularExpressions;

namespace SearchApp
{
    /// <summary>The opening results on disk: the server's last first-page answer for one query. The app writes it after every
    /// search and the background watcher (--watch) keeps it current, so a starting window lists results before it has asked
    /// the server anything. File: the query on the first line, the /api/query JSON after it.</summary>
    public static class FirstPage
    {
        public static string FilePath { get { return Path.Combine(Watcher.BaseDir, "first-page.txt"); } }
        static readonly object sync = new object();

        /// <summary>Content searches are slow and not refreshed in the background: nothing is kept for them.</summary>
        public static bool Keeps(string q) { return q != null && q.IndexOf('\n') < 0 && !Regex.IsMatch(q, @"(^|\s)/(fts|full-text-search|chroma|semantic|clip|face)\b"); }

        public static void Save(string q, string json)
        {
            if (!Keeps(q) || string.IsNullOrEmpty(json)) return;
            lock (sync)
            {
                try
                {
                    Directory.CreateDirectory(Watcher.BaseDir);
                    string tmp = FilePath + "." + System.Diagnostics.Process.GetCurrentProcess().Id + ".tmp";
                    File.WriteAllText(tmp, q + "\n" + json, new UTF8Encoding(false));
                    if (File.Exists(FilePath)) File.Replace(tmp, FilePath, null); else File.Move(tmp, FilePath);
                }
                catch { }
            }
        }

        /// <summary>The kept answer for exactly this query, or null.</summary>
        public static QueryResult Load(string q)
        {
            try
            {
                if (!Keeps(q) || !File.Exists(FilePath)) return null;
                string s = File.ReadAllText(FilePath, Encoding.UTF8);
                int nl = s.IndexOf('\n');
                if (nl < 0 || s.Substring(0, nl) != q) return null;
                var r = Api.ParseQuery(Api.Js.DeserializeObject(s.Substring(nl + 1)));
                return r.Results.Count > 0 ? r : null;
            }
            catch { return null; }
        }
    }
}
