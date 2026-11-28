package demo;

import dev.dibs.jpa.DibsRoot;
import javax.persistence.Entity;
import javax.persistence.GeneratedValue;
import javax.persistence.Id;
import javax.persistence.ManyToOne;

/** A child. {@code @DibsRoot} raises the note version when a comment changes, so a stale editor fails its check. */
@Entity
public class Comment {
    @Id @GeneratedValue Long id;
    @ManyToOne @DibsRoot Note note;
    String text;

    protected Comment() {}
    public Comment(Note note, String text) { this.note = note; this.text = text; }

    public String getText() { return text; }
}
