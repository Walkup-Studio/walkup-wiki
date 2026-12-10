CREATE TABLE IF NOT EXISTS public.wiki_path (
  workspace_id UUID NOT NULL,
  target_id UUID NOT NULL,
  slug TEXT NOT NULL,
  PRIMARY KEY (workspace_id, target_id)
);

-- The workspace itself uses the workspace ID as its target ID. Other
-- targets are pages and can use the same slug in different workspaces.
CREATE UNIQUE INDEX IF NOT EXISTS wiki_path_workspace_slug_key
  ON public.wiki_path (slug)
  WHERE target_id = workspace_id;

CREATE UNIQUE INDEX IF NOT EXISTS wiki_path_page_slug_key
  ON public.wiki_path (workspace_id, slug)
  WHERE target_id <> workspace_id;

-- Keep mappings after deletion so an old bookmark can never resolve to
-- a different workspace or page that happens to have the same title.
COMMENT ON TABLE public.wiki_path IS
  'Permanent workspace and page path assignments, including retired targets';
