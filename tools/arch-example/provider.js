// LRCLIB lyrics provider for Moodify (.arch module).
//
// Works on both hosts:
//  - Android: QuickJS runtime (see MODULES.md in the Android repo)
//  - PC: ArchModuleManager (Qt QJSEngine) via its fetch() shim
//
// Written in promise-chain style (no async/await syntax): Qt's
// QJSEngine parser rejects async/await, while Android's QuickJS
// accepts both styles. Everything else follows the Android module
// spec: CommonJS exports, getLyrics(song, context), null when the
// service has nothing, fetch() provided by the host.

function lrclibJson(url) {
  return fetch(url, { headers: { 'Accept': 'application/json' } }).then(function(res) {
    if (!res.ok) return null;
    return res.json();
  });
}

module.exports = {
  getLyrics: function(song, context) {
    var artist = (song.artists && song.artists[0]) || song.artist || '';
    var title = song.title || '';
    if (!title) return null;

    var getUrl = 'https://lrclib.net/api/get'
      + '?artist_name=' + encodeURIComponent(artist)
      + '&track_name=' + encodeURIComponent(title);

    return lrclibJson(getUrl).then(function(data) {
      if (data && data.syncedLyrics) {
        return { format: 'lrc', lyrics: data.syncedLyrics };
      }
      var searchUrl = 'https://lrclib.net/api/search'
        + '?track_name=' + encodeURIComponent(title)
        + (artist ? '&artist_name=' + encodeURIComponent(artist) : '');
      return lrclibJson(searchUrl).then(function(results) {
        if (results && results.length) {
          for (var i = 0; i < results.length; i++) {
            if (results[i].syncedLyrics) {
              return { format: 'lrc', lyrics: results[i].syncedLyrics };
            }
          }
        }
        return null;
      });
    });
  }
};
