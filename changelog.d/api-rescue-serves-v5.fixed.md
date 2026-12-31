- When the database could not be opened, `/v5/` answered 404. It now serves the
  page, which says what happened and offers the repair and the restart.
  `GET /api/startup` answers there too, with the phase `rescue`.
