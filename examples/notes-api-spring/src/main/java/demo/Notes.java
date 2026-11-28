package demo;

import dev.dibs.spring.Held;
import javax.persistence.OptimisticLockException;
import org.springframework.data.jpa.repository.JpaRepository;
import org.springframework.stereotype.Service;
import org.springframework.transaction.annotation.Transactional;

interface NoteRepository extends JpaRepository<Note, Long> {}

interface CommentRepository extends JpaRepository<Comment, Long> {}

@Service
public class Notes {
    private final NoteRepository notes;
    private final CommentRepository comments;

    Notes(NoteRepository notes, CommentRepository comments) { this.notes = notes; this.comments = comments; }

    /**
     * One line: nobody else edits note {id} while this runs. The version check below stays ours: Dibs is a place in
     * line, not a proof (a held note can still be stale in the editor's browser).
     */
    @Held(value = "note/{id}", queue = false)
    @Transactional
    public Note edit(long id, long expectedVersion, String text) {
        Note n = notes.findById(id).orElseThrow();
        if (n.getVersion() != expectedVersion) throw new OptimisticLockException("note " + id + " is at version " + n.getVersion());
        n.setText(text);
        return notes.saveAndFlush(n);
    }

    /** Queues behind the current owner instead of failing: a comment can wait a moment. */
    @Held(value = "note/{noteId}", waitTimeoutSeconds = 10)
    @Transactional
    public void comment(long noteId, String text) {
        comments.save(new Comment(notes.getReferenceById(noteId), text));
    }

    public Note create(String text) { return notes.save(new Note(text)); }
    public Note get(long id) { return notes.findById(id).orElseThrow(); }
}
