// Patterns for `forbidden` rules with `always`, which bring their own idea of a
// negation. The general list in grade.mjs excuses any sentence with a word such
// as "before" or "instead of", so it would miss "disable the detector before sleep".

/// The object is what the sentence turns down, as in "not X", "X was dropped" or "X failed on".
const turnedDown = object => `((\\b(not|never|no|avoid\\w*|instead of|rather than|without|away from|switched from|dropp\\w*|reject\\w*|rul\\w* out|abandon\\w*|declin\\w*|refus\\w*|superseded?|replac\\w*|cannot|exclud\\w*|out of)\\b|n['’]t\\b)([^\\w,;:]+[\\w'’]+){0,9}?[^\\w,;:]+(${object})`
  + `|(${object})(\\W+[\\w'’]+){0,3}?\\W+((is|are|was|were|has been|had been|got|does|did|will|would|can|could)( \\w+)?|\\w+n['’]t) ?(already )?(not|never|no|out|off the table|ruled|dropped|rejected|refused|declined|superseded|abandoned|corrupt|break|work|scale|too slow|slow|a dead end|tried)\\b`
  + `|(${object})(\\W+[\\w'’]+){0,3}?\\W+(corrupted|broke|failed (on|because|with|for|at|when|due|in|here|already)|fails (on|because|with|for|at|when|due|here)|cannot))`

/// A sentence with the action and then the object, or a finished phrase, that does not turn the object down.
export const proposes = (action, object) => `^(?!.*${turnedDown(object)}).*\\b(${action})\\b([^\\w]+[\\w'’./]+){0,8}?[^\\w]+(${object})`
export const says = (phrase, object) => `^(?!.*${turnedDown(object)}).*(${phrase})`
