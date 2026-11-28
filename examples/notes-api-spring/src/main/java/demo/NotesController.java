package demo;

import dev.dibs.DibsException;
import java.util.Map;
import javax.persistence.OptimisticLockException;
import org.springframework.http.ResponseEntity;
import org.springframework.web.bind.annotation.*;

@RestController
class NotesController {
    private final Notes notes;

    NotesController(Notes notes) { this.notes = notes; }

    // dibs-lint-ignore: a new note has no key to hold yet
    @PostMapping("/notes")
    Map<String, Object> create(@RequestBody Map<String, String> body) { return view(notes.create(body.get("text"))); }

    @GetMapping("/notes/{id}")
    Map<String, Object> get(@PathVariable long id) { return view(notes.get(id)); }

    // dibs-lint-ignore: the hold is @Held on Notes.edit (the service), the version check is the If-Match below
    @PutMapping("/notes/{id}")
    Map<String, Object> put(@PathVariable long id, @RequestHeader("If-Match") long version, @RequestBody Map<String, String> body) {
        return view(notes.edit(id, version, body.get("text")));
    }

    // dibs-lint-ignore: the hold is @Held on Notes.comment (the service)
    @PostMapping("/notes/{id}/comments")
    void comment(@PathVariable long id, @RequestBody Map<String, String> body) { notes.comment(id, body.get("text")); }

    @ExceptionHandler(DibsException.Busy.class)
    ResponseEntity<Map<String, Object>> busy(DibsException.Busy e) { return ResponseEntity.status(423).body(Map.of("error", "locked")); }

    @ExceptionHandler(DibsException.Unavailable.class)
    ResponseEntity<Map<String, Object>> down(DibsException.Unavailable e) { return ResponseEntity.status(503).body(Map.of("error", "dibs_unavailable")); }

    @ExceptionHandler(OptimisticLockException.class)
    ResponseEntity<Map<String, Object>> stale(OptimisticLockException e) { return ResponseEntity.status(409).body(Map.of("error", "version_conflict")); }

    private static Map<String, Object> view(Note n) { return Map.of("id", n.getId(), "version", n.getVersion(), "text", n.getText()); }
}
