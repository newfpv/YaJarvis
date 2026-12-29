<script>
  import { page } from "$app/state";
  import Person from "./components/Person.svelte";
  let id = $derived(page.params.id);
</script>

{#key id}
  <Person personId={id} />
{/key}
