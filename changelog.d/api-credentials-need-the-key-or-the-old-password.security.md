- A web session without the API key no longer changes the credentials on its
  own. Changing the admin password then needs the current one
  (`old_password`), and the settings route refuses to write `[daemon] api_key`
  or `[auth]` for such a session. A caller holding the API key is unchanged.
