- A tracker's failure reason or warning that quotes back a short or letters-only
  key from the announce address is now masked in the journal and in the error
  shown for the torrent. The pieces masked follow the tracker address rule
  (everything but `announce` and `scrape` in the path, and the query values),
  not a minimum length of twelve characters.
